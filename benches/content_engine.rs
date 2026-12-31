//! Criterion performance benchmarking suite for Stoke CMS (`T6.2`).
//!
//! Generates a deterministic, zero-validation-error 2,050-entry flat-file corpus inside an
//! isolated `TempDir` (never mutating the repository workspace) covering:
//! - 50 authors (`/authors/{slug}`)
//! - 200 structured hierarchical pages (`/{parent_uri}/{slug}` with nested Replicator blocks)
//! - 1,200 dated articles (`/articles/{year}/{slug}` with author/article relations, tags, topics,
//!   nested Replicator blocks, featured images, and rich Markdown bodies)
//! - 600 documentation guides (`/docs/{slug}` with related docs, tags, callouts, and Markdown)
//! - 20 tags + 12 topics taxonomies, `site` global, `main` navigation, Zero-JS MiniJinja
//!   templates, and realistic procedural 1600x900 / 800x800 raster JPEG assets with `.meta` sidecars
//!
//! Benchmarks measured:
//! 1. **Cold boot**: full `ContentGraph::build` and `ContentStore::open` across 2,050 entries.
//! 2. **Uncached SSR**: lock-free `ArcSwap<ContentGraph>` load + `SiteRouter` + `DataCascade` +
//!    lazy `LazyEntry` augmentation + MiniJinja render + BLAKE3 ETag (target: p99 < 2 ms).
//! 3. **Cached HTML**: `StaticHtmlCache` hit lookup + `If-None-Match` 304 check + tag invalidation
//!    (target: < 0.3 ms).
//! 4. **SQLite FTS5 Search**: `SqliteFts5Search` BM25 ranking + `<mark>` snippets across 2,050
//!    entries (target: < 5 ms).
//! 5. **Media Transform Pipeline**: `fast_image_resize` Lanczos3 linear-u16 SIMD resize + pure-Rust
//!    WebP / AVIF encoding + `ImageTransformer` BLAKE3 disk cache hits.
//!
//! Run with:
//! ```bash
//! cargo bench --bench content_engine
//! STOKE_BENCH_PERCENTILES=1 cargo bench --bench content_engine -- --noplot
//! ```

use std::fmt::Write as _;
use std::fs;
use std::hint::black_box;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use image::codecs::jpeg::JpegEncoder;
use image::{ExtendedColorType, RgbImage};
use indexmap::IndexMap;
use laravel::http::header::{HeaderValue, IF_NONE_MATCH};
use laravel::http::Request;
use minijinja::Value as MiniJinjaValue;
use stoke_core::augment::Augmenter;
use stoke_core::config::{MediaFit, StokeConfig};
use stoke_core::search::{SearchIndex, SqliteFts5Search};
use stoke_core::store::{ContentGraph, ContentStore};
use stoke_media::{
    AssetMeta, DEFAULT_FOCAL_POINT, HARD_MAX_DECODE_PIXELS, ImageTransformer, LocalMediaDisk,
    MediaService, OutputFormat, SvgUploadPolicy, compute_geometry, decode_raster_safe,
    encode_pixels, resize_color_correct, serialize_sidecar_yaml, sidecar_path_for,
};
use stoke_templates::{
    CascadeRequest, DataCascade, LazyCascadeContext, LazyEntry, RenderScope, RouteMatch,
    SiteRouter, TemplateEngine, TemplateEngineConfig,
};
use tempfile::TempDir;
use tokio::runtime::Runtime;

use app::http::handlers::http_utils::if_none_match_matches;
use app::http::middleware::html_cache::{
    CachedHtmlResponse, StaticHtmlCache, compute_cache_expiry, compute_cache_tags,
};
use app::state::SignedMediaUrlResolver;

const NUM_AUTHORS: usize = 50;
const NUM_PAGE_ROOTS: usize = 20;
const NUM_PAGE_CHILDREN_PER_ROOT: usize = 9; // 20 + 20*9 = 200 structured pages
const NUM_ARTICLES: usize = 1_200;
const NUM_DOCS: usize = 600;
const TOTAL_EXPECTED_ENTRIES: usize =
    NUM_AUTHORS + NUM_PAGE_ROOTS * (1 + NUM_PAGE_CHILDREN_PER_ROOT) + NUM_ARTICLES + NUM_DOCS;

const BENCH_HOST: &str = "bench.stoke.example";
const BENCH_SIGNING_KEY: &[u8] = b"stoke-benchmark-deterministic-signing-key-32b";

const TAGS: &[&str] = &[
    "rust",
    "performance",
    "flatfile",
    "minijinja",
    "architecture",
    "blueprints",
    "seo",
    "security",
    "media",
    "mcp",
    "search",
    "caching",
    "workflows",
    "git",
    "axum",
    "tokio",
    "sqlite",
    "editorial",
    "design",
    "accessibility",
];

const TOPICS: &[&str] = &[
    "content-engine",
    "zero-js-templating",
    "ai-native-cms",
    "edge-delivery",
    "image-pipeline",
    "full-text-search",
    "multi-site",
    "editorial-ops",
    "schema-design",
    "security-hardening",
    "git-workflows",
    "benchmarks",
];

const DOC_SECTIONS: &[&str] = &[
    "Getting Started",
    "Content Modeling",
    "Blueprints & Schemas",
    "Templating & Cascade",
    "Media & SEO",
    "MCP & Automation",
];

struct BenchmarkCorpus {
    _dir: TempDir,
    root: PathBuf,
    config: StokeConfig,
    store: Arc<ContentStore>,
    templates: Arc<TemplateEngine>,
    site_router: Arc<SiteRouter>,
    html_cache: Arc<StaticHtmlCache>,
    fts_search: Arc<SqliteFts5Search>,
    image_transformer: Arc<ImageTransformer>,
    hero_jpeg_bytes: Vec<u8>,
    article_uris: Vec<String>,
    nested_page_uris: Vec<String>,
    cached_article_uri: String,
    cached_article_etag: String,
    cached_article_entry_id: String,
    fixed_now: DateTime<Utc>,
}

impl BenchmarkCorpus {
    fn build(rt: &Runtime) -> Self {
        let dir = TempDir::new().expect("create isolated benchmark TempDir");
        let root = dir.path().to_path_buf();
        let fixed_now = Utc::now();

        let hero_jpeg_bytes = generate_corpus_on_disk(&root);

        let config = StokeConfig::load_from_file(root.join("config/stoke.yaml"))
            .expect("load generated benchmark config/stoke.yaml");

        let store = Arc::new(
            rt.block_on(ContentStore::open(root.clone(), config.clone()))
                .expect("open ContentStore over 2,050-entry corpus"),
        );

        let graph = store.load();
        assert_eq!(
            graph.entries_by_id.len(),
            TOTAL_EXPECTED_ENTRIES,
            "expected exactly {TOTAL_EXPECTED_ENTRIES} entries in synthetic corpus"
        );
        assert!(
            graph.validation_issues.is_empty(),
            "benchmark corpus must load with 0 validation issues; got {} (first 5: {:#?})",
            graph.validation_issues.len(),
            graph.validation_issues.iter().take(5).collect::<Vec<_>>()
        );

        let asset_root = root.join(&config.storage.asset_root);
        let cache_dir = root.join(&config.storage.image_cache_dir);
        let disk = Arc::new(LocalMediaDisk::new(&asset_root).with_url_prefix("/assets"));
        let media_service = Arc::new(
            MediaService::new(
                config.storage.default_disk.clone(),
                disk,
                config.media.clone(),
            )
            .with_svg_policy(SvgUploadPolicy::Sanitize),
        );
        let image_transformer = Arc::new(ImageTransformer::new(
            Arc::clone(&media_service),
            cache_dir,
            config.media.clone(),
        ));

        let media_resolver = Arc::new(SignedMediaUrlResolver::new(
            asset_root,
            Arc::new(config.media.clone()),
            Arc::from(BENCH_SIGNING_KEY),
        ));
        let templates = Arc::new(
            TemplateEngine::with_config(
                root.join("templates"),
                TemplateEngineConfig::default().with_media_resolver(media_resolver),
            )
            .expect("initialize TemplateEngine over benchmark templates"),
        );

        let site_router = Arc::new(SiteRouter::new());

        // Pre-warm FTS5 search index over all 2,050 entries.
        let fts_search = Arc::new(
            rt.block_on(async {
                let idx = SqliteFts5Search::in_memory()
                    .await
                    .expect("create in-memory SQLite FTS5 index");
                idx.rebuild_all(&graph)
                    .await
                    .expect("hydrate FTS5 index across 2,050 entries");
                idx
            }),
        );

        // Select diverse real URIs for SSR & HTML cache benchmarks.
        let article_uris: Vec<String> = (0..16)
            .map(|i| {
                let idx = i * 73 + 1;
                let year = 2023 + (idx % 3);
                format!("/articles/{year}/stoke-architecture-note-{idx:04}")
            })
            .collect();

        let nested_page_uris: Vec<String> = (0..NUM_PAGE_ROOTS)
            .map(|r| format!("/section-{r:02}/guide-{r:02}-05"))
            .collect();

        // Populate StaticHtmlCache with rendered HTML for 64 real routes so hash-table sizing
        // and tag-index cardinality mirror a warm production site.
        let html_cache = Arc::new(StaticHtmlCache::new(true, 3600));
        let mut cached_article_etag = String::new();
        let mut cached_article_entry_id = String::new();

        for (i, uri) in article_uris
            .iter()
            .chain(nested_page_uris.iter())
            .enumerate()
        {
            let (html, etag, route_match) =
                render_uncached_ssr(&store, &site_router, &templates, uri, fixed_now);
            let tags = compute_cache_tags(&route_match, &graph);
            let expires_at = compute_cache_expiry(&graph, fixed_now, html_cache.ttl());
            if i == 0 {
                cached_article_etag = etag.clone();
                if let RouteMatch::Entry { entry, .. } = &route_match {
                    cached_article_entry_id = entry.id.clone();
                }
            }
            html_cache.insert(
                "default",
                uri,
                CachedHtmlResponse::new(
                    Arc::from(html.into_bytes()),
                    Arc::from(etag.as_str()),
                    Arc::from("text/html; charset=utf-8"),
                    fixed_now,
                    expires_at,
                    tags,
                ),
            );
        }
        assert!(
            !cached_article_etag.is_empty() && !cached_article_entry_id.is_empty(),
            "failed to prime StaticHtmlCache with benchmark article"
        );

        // Pre-warm BLAKE3 image disk cache for the warm-cache benchmark.
        rt.block_on(async {
            let first = image_transformer
                .transform_preset("card", "heroes/benchmark-hero.jpg")
                .await
                .expect("warm card WebP derivative cache");
            assert!(!first.bytes.is_empty());
        });

        Self {
            _dir: dir,
            root,
            config,
            store,
            templates,
            site_router,
            html_cache,
            fts_search,
            image_transformer,
            hero_jpeg_bytes,
            cached_article_uri: article_uris[0].clone(),
            article_uris,
            nested_page_uris,
            cached_article_etag,
            cached_article_entry_id,
            fixed_now,
        }
    }
}

/// Runs the exact production uncached SSR pipeline (`src/http/handlers/public.rs`):
/// lock-free `ArcSwap` load -> `SiteRouter` -> `DataCascade` -> `LazyEntry` -> MiniJinja -> BLAKE3 ETag.
fn render_uncached_ssr(
    store: &ContentStore,
    site_router: &SiteRouter,
    templates: &TemplateEngine,
    uri: &str,
    now: DateTime<Utc>,
) -> (String, String, RouteMatch) {
    let graph = store.load();
    let cascade_req = CascadeRequest::from_uri(BENCH_HOST, uri);
    let route_match =
        site_router.resolve_request_at(&graph, &cascade_req.host, &cascade_req.path, false, now);
    assert!(
        !route_match.is_not_found(),
        "benchmark URI '{uri}' unexpectedly resolved to NotFound"
    );

    let template = route_match
        .template_candidates()
        .iter()
        .find(|candidate| templates.has_template(candidate))
        .expect("benchmark route must resolve to an existing template");

    let augmenter = Augmenter::new(&graph);
    let lazy_entry = match &route_match {
        RouteMatch::Entry { entry, .. } => {
            Some(Arc::new(LazyEntry::new(Arc::clone(&graph), Arc::clone(entry))))
        }
        _ => None,
    };

    let cascade = if lazy_entry.is_some() {
        DataCascade::assemble_lazy_base_with_options(&augmenter, &route_match, &cascade_req, false, now)
    } else {
        DataCascade::assemble_with_options(&augmenter, &route_match, &cascade_req, false, now)
    };

    let mut base_vars: IndexMap<String, MiniJinjaValue> = cascade
        .variables()
        .iter()
        .map(|(k, v)| (k.clone(), MiniJinjaValue::from_serialize(v)))
        .collect();
    base_vars.insert("is_preview".to_owned(), MiniJinjaValue::from(false));

    let ctx = LazyCascadeContext::new(base_vars, lazy_entry);
    let scope = RenderScope::new(
        Arc::clone(&graph),
        route_match.site().handle.clone(),
        route_match.matched_path().to_owned(),
    )
    .with_include_drafts(false)
    .with_now(now);

    let html = templates
        .render_with_graph(template, MiniJinjaValue::from_object(ctx), scope)
        .expect("render benchmark MiniJinja template");
    let etag = blake3::hash(html.as_bytes()).to_hex().to_string();

    (html, etag, route_match)
}

fn build_if_none_match_request(uri: &str, quoted_etag: &str) -> Request {
    let http_req = laravel::axum::http::Request::builder()
        .method("GET")
        .uri(uri)
        .header(
            IF_NONE_MATCH,
            HeaderValue::from_str(quoted_etag).expect("valid ETag header"),
        )
        .body(laravel::axum::body::Body::empty())
        .expect("build HTTP request");
    Request::from_http(http_req)
}

// =============================================================================
// Synthetic 2,050-Entry Corpus Generator
// =============================================================================

fn write_text(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(&path, content).expect("write benchmark fixture file");
}

fn write_bytes(root: &Path, rel: &str, bytes: &[u8]) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(&path, bytes).expect("write benchmark binary file");
}

/// Generates a rich procedural RGB image (gradients + high-frequency texture patterns) encoded as
/// JPEG so decode/resize/WebP/AVIF codecs perform realistic photographic work.
fn generate_procedural_jpeg(width: u32, height: u32, quality: u8) -> Vec<u8> {
    let mut img = RgbImage::new(width, height);
    for (x, y, px) in img.enumerate_pixels_mut() {
        let fx = (x * 255 / width.max(1)) as u8;
        let fy = (y * 255 / height.max(1)) as u8;
        let wave = (((x.wrapping_mul(17) ^ y.wrapping_mul(31)) & 0x3F) as u8).wrapping_mul(3);
        let r = fx.wrapping_add(wave / 3);
        let g = fy.wrapping_add((x.wrapping_add(y) & 0x1F) as u8 * 4);
        let b = (255u8.saturating_sub(fx / 2)).wrapping_add(wave / 4);
        *px = image::Rgb([r, g, b]);
    }

    let mut out = Vec::with_capacity((width * height / 4) as usize);
    let mut encoder = JpegEncoder::new_with_quality(&mut out, quality);
    encoder
        .encode(img.as_raw(), width, height, ExtendedColorType::Rgb8)
        .expect("encode procedural benchmark JPEG");
    out
}

fn generate_corpus_on_disk(root: &Path) -> Vec<u8> {
    // 1. config/stoke.yaml
    write_text(
        root,
        "config/stoke.yaml",
        r##"brand:
  name: "Stoke Benchmark Studio"
  accent_hex: "#1B1B1F"
  cp_prefix: /cp
sites:
  - handle: default
    name: "Stoke Benchmark Studio"
    locale: en
    url_prefix: /
    url: https://bench.stoke.example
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
cache:
  enabled: true
  ttl_seconds: 3600
"##,
    );

    // 2. Reusable Fieldset & Global Blocks
    write_text(
        root,
        "fieldsets/seo.yaml",
        r#"handle: seo
title: SEO Settings
fields:
  - handle: title
    display: SEO Title
    type: text
  - handle: description
    display: Meta Description
    type: textarea
"#,
    );

    write_text(
        root,
        "blocks/hero.yaml",
        r#"handle: hero
namespace: blocks
title: Hero Banner
sections:
  main:
    display: Hero
    fields:
      - handle: heading
        display: Heading
        type: text
        required: true
      - handle: lead
        display: Lead
        type: textarea
        required: true
      - handle: cta_label
        display: CTA Label
        type: text
      - handle: cta_url
        display: CTA URL
        type: text
"#,
    );

    write_text(
        root,
        "blocks/callout.yaml",
        r#"handle: callout
namespace: blocks
title: Callout
sections:
  main:
    display: Callout
    fields:
      - handle: title
        display: Title
        type: text
        required: true
      - handle: body
        display: Body
        type: markdown
        required: true
      - handle: tone
        display: Tone
        type: select
        default: info
        config:
          options:
            info: Info
            tip: Tip
            warning: Warning
"#,
    );

    write_text(
        root,
        "blocks/feature_grid.yaml",
        r#"handle: feature_grid
namespace: blocks
title: Feature Grid
sections:
  main:
    display: Feature Grid
    fields:
      - handle: heading
        display: Heading
        type: text
        required: true
      - handle: summary
        display: Summary
        type: textarea
        required: true
      - handle: highlights
        display: Highlights
        type: markdown
        required: true
"#,
    );

    // 3. Blueprints
    write_text(
        root,
        "blueprints/globals/site.yaml",
        r#"handle: site
title: Site Settings
sections:
  main:
    display: Identity
    fields:
      - handle: site_name
        display: Site Name
        type: text
        required: true
      - handle: tagline
        display: Tagline
        type: textarea
        required: true
      - handle: description
        display: Description
        type: textarea
      - handle: footer_note
        display: Footer Note
        type: text
"#,
    );

    write_text(
        root,
        "blueprints/collections/authors/author.yaml",
        r#"handle: author
title: Author
sections:
  main:
    display: Profile
    fields:
      - handle: title
        display: Name
        type: text
        required: true
      - handle: role
        display: Role
        type: text
        required: true
      - handle: avatar
        display: Avatar
        type: asset
      - handle: bio
        display: Bio
        type: markdown
  seo:
    display: SEO
    placement: sidebar
    fields:
      - import: seo
        prefix: seo_
"#,
    );

    write_text(
        root,
        "blueprints/collections/pages/page.yaml",
        r#"handle: page
title: Page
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
        required: true
      - handle: accent_note
        display: Section Note
        type: text
      - handle: blocks
        display: Page Blocks
        type: replicator
        config:
          blocks:
            - hero
            - feature_grid
            - callout
  seo:
    display: SEO
    placement: sidebar
    fields:
      - import: seo
        prefix: seo_
"#,
    );

    write_text(
        root,
        "blueprints/collections/articles/article.yaml",
        r#"handle: article
title: Article
sections:
  main:
    display: Content
    fields:
      - handle: title
        display: Title
        type: text
        required: true
      - handle: excerpt
        display: Excerpt
        type: textarea
        required: true
      - handle: author
        display: Author
        type: entries
        required: true
        config:
          collections:
            - authors
          max_items: 1
      - handle: related_articles
        display: Related Articles
        type: entries
        config:
          collections:
            - articles
          max_items: 3
      - handle: featured_image
        display: Featured Image
        type: asset
      - handle: blocks
        display: Inline Blocks
        type: replicator
        config:
          blocks:
            - callout
            - feature_grid
  meta:
    display: Taxonomies & SEO
    placement: sidebar
    fields:
      - handle: tags
        display: Tags
        type: terms
        config:
          taxonomies:
            - tags
      - handle: topics
        display: Topics
        type: terms
        config:
          taxonomies:
            - topics
      - import: seo
        prefix: seo_
"#,
    );

    write_text(
        root,
        "blueprints/collections/docs/doc.yaml",
        r#"handle: doc
title: Documentation Guide
sections:
  main:
    display: Guide
    fields:
      - handle: title
        display: Title
        type: text
        required: true
      - handle: section
        display: Section
        type: text
        required: true
      - handle: summary
        display: Summary
        type: textarea
        required: true
      - handle: related_docs
        display: Related Guides
        type: entries
        config:
          collections:
            - docs
          max_items: 2
      - handle: blocks
        display: Callouts
        type: replicator
        config:
          blocks:
            - callout
      - handle: tags
        display: Tags
        type: terms
        config:
          taxonomies:
            - tags
  seo:
    display: SEO
    placement: sidebar
    fields:
      - import: seo
        prefix: seo_
"#,
    );

    // 4. Collection & Taxonomy Configs
    write_text(
        root,
        "content/collections/authors/collection.yaml",
        "title: Authors\nroute: /authors/{slug}\ntemplate: authors/show.html\nlayout: layouts/base.html\ndefault_blueprint: collections/authors/author\n",
    );
    write_text(
        root,
        "content/collections/pages/collection.yaml",
        "title: Pages\nroute: /{parent_uri}/{slug}\ntemplate: pages/show.html\nlayout: layouts/base.html\nstructured: true\ndefault_blueprint: collections/pages/page\n",
    );
    write_text(
        root,
        "content/collections/articles/collection.yaml",
        "title: Articles\nroute: /articles/{year}/{slug}\ntemplate: articles/show.html\nlayout: layouts/base.html\ndated: true\nsort_field: published_at\nsort_dir: desc\ndefault_blueprint: collections/articles/article\ntaxonomies:\n  - tags\n  - topics\n",
    );
    write_text(
        root,
        "content/collections/docs/collection.yaml",
        "title: Documentation\nroute: /docs/{slug}\ntemplate: docs/show.html\nlayout: layouts/base.html\ndefault_blueprint: collections/docs/doc\ntaxonomies:\n  - tags\n",
    );

    write_text(
        root,
        "content/taxonomies/tags/taxonomy.yaml",
        "title: Tags\nroute: /tags/{slug}\n",
    );
    for (idx, tag) in TAGS.iter().enumerate() {
        write_text(
            root,
            &format!("content/taxonomies/tags/{tag}.yaml"),
            &format!("id: term_tag_{idx:02}\nslug: {tag}\ntitle: {}\n", title_case(tag)),
        );
    }

    write_text(
        root,
        "content/taxonomies/topics/taxonomy.yaml",
        "title: Topics\nroute: /topics/{slug}\n",
    );
    for (idx, topic) in TOPICS.iter().enumerate() {
        write_text(
            root,
            &format!("content/taxonomies/topics/{topic}.yaml"),
            &format!(
                "id: term_topic_{idx:02}\nslug: {topic}\ntitle: {}\n",
                title_case(topic)
            ),
        );
    }

    // 5. Globals & Navigation
    write_text(
        root,
        "content/globals/site.yaml",
        r#"blueprint: globals/site
site_name: "Stoke Benchmark Studio"
tagline: "Sub-millisecond Rust flat-file content engine benchmarks."
description: "High-throughput Zero-JS MiniJinja delivery and SQLite FTS5 search benchmarks for Stoke CMS."
footer_note: "Stoke CMS Performance Suite"
"#,
    );

    write_text(
        root,
        "content/trees/navigations/main.yaml",
        r#"title: Primary Navigation
tree:
  - id: nav_home
    title: Hub 00
    entry_id: page_root_00
  - id: nav_articles
    title: Articles
    url: /articles
  - id: nav_docs
    title: Docs
    url: /docs/doc-guide-0001
  - id: nav_authors
    title: Authors
    entry_id: author_0001
"#,
    );

    // 6. Media Assets + Sidecars (procedural 1600x900 hero + 800x800 avatar)
    let hero_jpeg = generate_procedural_jpeg(1600, 900, 88);
    let hero_hash = blake3::hash(&hero_jpeg).to_hex().to_string();
    write_bytes(
        root,
        "storage/app/public/assets/heroes/benchmark-hero.jpg",
        &hero_jpeg,
    );
    let hero_meta = AssetMeta {
        alt: Some(stoke_media::LocalizedText::from(
            "Architectural editorial studio benchmark hero cover",
        )),
        caption: Some("Procedural 1600x900 benchmark raster asset".to_owned()),
        credit: Some("Stoke Benchmark Suite".to_owned()),
        focal_point: [0.5, 0.4],
        width: Some(1600),
        height: Some(900),
        mime: "image/jpeg".to_owned(),
        bytes: hero_jpeg.len() as u64,
        content_hash: Some(hero_hash),
        updated_at: None,
        custom: Default::default(),
    };
    let hero_sidecar_rel = sidecar_path_for("heroes/benchmark-hero.jpg").expect("hero sidecar");
    write_text(
        root,
        &format!("storage/app/public/assets/{hero_sidecar_rel}"),
        &serialize_sidecar_yaml(&hero_meta).expect("serialize hero sidecar"),
    );

    let avatar_jpeg = generate_procedural_jpeg(800, 800, 85);
    let avatar_hash = blake3::hash(&avatar_jpeg).to_hex().to_string();
    write_bytes(
        root,
        "storage/app/public/assets/avatars/author-default.jpg",
        &avatar_jpeg,
    );
    let avatar_meta = AssetMeta {
        alt: Some(stoke_media::LocalizedText::from("Author editorial portrait")),
        caption: None,
        credit: None,
        focal_point: DEFAULT_FOCAL_POINT,
        width: Some(800),
        height: Some(800),
        mime: "image/jpeg".to_owned(),
        bytes: avatar_jpeg.len() as u64,
        content_hash: Some(avatar_hash),
        updated_at: None,
        custom: Default::default(),
    };
    let avatar_sidecar_rel =
        sidecar_path_for("avatars/author-default.jpg").expect("avatar sidecar");
    write_text(
        root,
        &format!("storage/app/public/assets/{avatar_sidecar_rel}"),
        &serialize_sidecar_yaml(&avatar_meta).expect("serialize avatar sidecar"),
    );

    // 7. Entries: 50 Authors
    let roles = [
        "Principal Systems Engineer",
        "Editorial Director",
        "Performance Architect",
        "Design Technologist",
        "Security Researcher",
    ];
    for i in 1..=NUM_AUTHORS {
        let role = roles[i % roles.len()];
        let slug = format!("author-{i:04}");
        let md = format!(
            "---\nid: author_{i:04}\nblueprint: collections/authors/author\ntitle: \"Author {i:04} Studio\"\nslug: {slug}\nstatus: published\npublished_at: 2024-01-10T09:00:00Z\nrole: \"{role}\"\navatar: avatars/author-default.jpg\nbio: \"Writes about Rust flat-file engines, deterministic YAML schemas, and Zero-JS MiniJinja delivery.\"\nseo_title: \"Author {i:04} Studio\"\nseo_description: \"{role} contributing to Stoke Benchmark Studio.\"\n---\n\nAuthor {i:04} focuses on lock-free ArcSwap snapshots and sub-millisecond SSR architecture.\n"
        );
        write_text(root, &format!("content/collections/authors/{slug}.md"), &md);
    }

    // 8. Entries: 200 Structured Pages (20 root hubs + 180 nested children) + Tree YAML
    let mut tree_yaml = String::from("tree:\n");
    for r in 0..NUM_PAGE_ROOTS {
        let root_id = format!("page_root_{r:02}");
        let root_slug = format!("section-{r:02}");
        let root_md = format!(
            "---\nid: {root_id}\nblueprint: collections/pages/page\ntitle: \"Section Hub {r:02}\"\nslug: {root_slug}\nstatus: published\npublished_at: 2024-02-01T08:00:00Z\nsummary: \"Structured parent landing hub for section {r:02} covering architecture and benchmarks.\"\naccent_note: \"Inherited section banner {r:02}\"\nblocks:\n  - id: blk_hero_r{r:02}\n    type: hero\n    enabled: true\n    heading: \"Section Hub {r:02}\"\n    lead: \"Lock-free flat-file publishing with structured ancestor cascade inheritance.\"\n    cta_label: \"Browse Articles\"\n    cta_url: \"/articles\"\n  - id: blk_grid_r{r:02}\n    type: feature_grid\n    enabled: true\n    heading: \"Core Capabilities\"\n    summary: \"Deterministic schemas, instant reloads, and Zero-JS SSR.\"\n    highlights: |\n      - **ArcSwap Snapshots:** Lock-free concurrent reads.\n      - **MiniJinja SSR:** Pure HTML without client hydration.\nseo_title: \"Section Hub {r:02}\"\nseo_description: \"Structured hub page {r:02} in the Stoke benchmark corpus.\"\n---\n\nOverview content for section hub {r:02}.\n"
        );
        write_text(root, &format!("content/collections/pages/{root_slug}.md"), &root_md);

        let _ = writeln!(tree_yaml, "  - entry: {root_id}\n    children:");
        for c in 1..=NUM_PAGE_CHILDREN_PER_ROOT {
            let child_id = format!("page_child_{r:02}_{c:02}");
            let child_slug = format!("guide-{r:02}-{c:02}");
            let child_md = format!(
                "---\nid: {child_id}\nblueprint: collections/pages/page\ntitle: \"Structured Guide {r:02}-{c:02}\"\nslug: {child_slug}\nstatus: published\npublished_at: 2024-03-01T08:00:00Z\nsummary: \"Nested child page {c:02} inheriting cascade metadata from section hub {r:02}.\"\nblocks:\n  - id: blk_hero_{r:02}_{c:02}\n    type: hero\n    enabled: true\n    heading: \"Structured Guide {r:02}-{c:02}\"\n    lead: \"Demonstrating nested structured page trees, ancestor promotion, and Replicator rendering.\"\n    cta_label: \"View Hub\"\n    cta_url: \"/{root_slug}\"\n  - id: blk_grid_{r:02}_{c:02}\n    type: feature_grid\n    enabled: true\n    heading: \"Benchmark Dimensions\"\n    summary: \"Zero-lock routing, lazy augmentation, and clean semantic HTML.\"\n    highlights: |\n      - **Deterministic serialization:** Zero-noise Git diffs.\n      - **Strict validation:** Draft 2020-12 JSON Schema.\n  - id: blk_call_{r:02}_{c:02}\n    type: callout\n    enabled: true\n    title: \"Performance Note\"\n    body: \"Nested pages resolve in O(1) via precomputed `entries_by_uri` indexes.\"\n    tone: tip\nseo_title: \"Structured Guide {r:02}-{c:02}\"\nseo_description: \"Nested structured page {r:02}-{c:02} for SSR benchmarking.\"\n---\n\n## Structured Page Architecture\n\nChild page {r:02}-{c:02} exercises Data Cascade ancestor inheritance, Replicator block dispatch, and MiniJinja template rendering.\n"
            );
            write_text(
                root,
                &format!("content/collections/pages/{child_slug}.md"),
                &child_md,
            );
            let _ = writeln!(tree_yaml, "      - entry: {child_id}\n        children: []");
        }
    }
    write_text(root, "content/trees/collections/pages.yaml", &tree_yaml);

    // 9. Entries: 1,200 Dated Articles
    for i in 1..=NUM_ARTICLES {
        let year = 2023 + (i % 3);
        let month = 1 + (i % 12);
        let day = 1 + (i % 28);
        let author_idx = 1 + (i % NUM_AUTHORS);
        let rel1 = 1 + (i % NUM_ARTICLES);
        let rel2 = 1 + ((i + 17) % NUM_ARTICLES);
        let tag1 = TAGS[i % TAGS.len()];
        let tag2 = TAGS[(i + 5) % TAGS.len()];
        let topic = TOPICS[i % TOPICS.len()];
        let slug = format!("stoke-architecture-note-{i:04}");
        let filename = format!("{year:04}-{month:02}-{day:02}.{slug}.md");

        let md = format!(
            "---\nid: art_{i:04}\nblueprint: collections/articles/article\ntitle: \"Rust Architecture Benchmark Note {i:04}: {tag1} & {topic}\"\nslug: {slug}\nstatus: published\npublished_at: {year:04}-{month:02}-{day:02}T10:30:00Z\nexcerpt: \"Deep dive #{i:04} into lock-free flatfile replication, ArcSwap snapshots, MiniJinja SSR latency, and SQLite FTS5 BM25 ranking.\"\nauthor: author_{author_idx:04}\nrelated_articles:\n  - art_{rel1:04}\n  - art_{rel2:04}\nfeatured_image: heroes/benchmark-hero.jpg\nblocks:\n  - id: blk_call_{i:04}\n    type: callout\n    enabled: true\n    title: \"Benchmark Takeaway #{i:04}\"\n    body: \"Combining **ArcSwap** snapshots with lazy MiniJinja objects keeps uncached SSR consistently under 2 milliseconds.\"\n    tone: tip\n  - id: blk_feat_{i:04}\n    type: feature_grid\n    enabled: true\n    heading: \"Key Metrics for Note {i:04}\"\n    summary: \"Tracked across 2,050 flat-file entries in continuous benchmarks.\"\n    highlights: |\n      - **Cold Boot:** Single-pass YAML 1.2 frontmatter parsing.\n      - **Search:** Porter-stemmed SQLite FTS5 BM25 queries.\n      - **Media:** SIMD linear-light resizing to WebP and AVIF.\ntags:\n  - {tag1}\n  - {tag2}\ntopics:\n  - {topic}\nseo_title: \"Rust Architecture Note {i:04}\"\nseo_description: \"Flat-file Rust CMS architecture analysis #{i:04} covering {tag1} and {topic}.\"\n---\n\n## Overview\n\nArticle {i:04} examines how Stoke delivers flatfile content at native Rust speed using `ArcSwap<ContentGraph>`, deterministic YAML Blueprints, and Zero-JS MiniJinja server rendering.\n\n## Key Architectural Patterns\n\n- Lock-free reads avoid mutex contention under concurrent HTTP traffic.\n- Lazy object augmentation parses Markdown and resolves entry relations only when accessed.\n- Tag-indexed static HTML caching invalidates affected routes in microseconds.\n\nRead the companion documentation guide at [Guide {i:04}](/docs/doc-guide-{:04}) or explore [all articles](/articles).\n",
            1 + (i % NUM_DOCS)
        );
        write_text(
            root,
            &format!("content/collections/articles/{filename}"),
            &md,
        );
    }

    // 10. Entries: 600 Documentation Guides
    for i in 1..=NUM_DOCS {
        let section = DOC_SECTIONS[i % DOC_SECTIONS.len()];
        let rel_doc = 1 + ((i + 3) % NUM_DOCS);
        let tag = TAGS[(i + 2) % TAGS.len()];
        let slug = format!("doc-guide-{i:04}");
        let md = format!(
            "---\nid: doc_{i:04}\nblueprint: collections/docs/doc\ntitle: \"Stoke Guide {i:04}: {section}\"\nslug: {slug}\nstatus: published\npublished_at: 2025-06-15T09:00:00Z\nsection: \"{section}\"\nsummary: \"Reference documentation #{i:04} explaining {section} patterns, validation rules, and performance tuning.\"\nrelated_docs:\n  - doc_{rel_doc:04}\nblocks:\n  - id: blk_doc_{i:04}\n    type: callout\n    enabled: true\n    title: \"Production Checklist\"\n    body: \"Always run `stoke validate --strict` before shipping Blueprint or template changes.\"\n    tone: info\ntags:\n  - {tag}\nseo_title: \"Guide {i:04}: {section}\"\nseo_description: \"Stoke CMS documentation guide #{i:04} for {section}.\"\n---\n\n## {section}\n\nDocumentation guide {i:04} details deterministic YAML serialization, safe path sandboxing, and SQLite FTS5 indexing for high-scale flat-file repositories.\n"
        );
        write_text(root, &format!("content/collections/docs/{slug}.md"), &md);
    }

    // 11. Zero-JS MiniJinja Templates
    write_text(
        root,
        "templates/layouts/base.html",
        r#"<!doctype html>
<html lang="{{ site.locale | default('en') }}">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  {{ seo_head() }}
</head>
<body>
  <header>
    <a href="/section-00">{{ globals.site.site_name | default(site.name) }}</a>
    <nav aria-label="Primary">
      {% for item in nav('main') %}
        <a href="{{ item.url }}"{% if item.is_current %} aria-current="page"{% endif %}>{{ item.title }}</a>
      {% endfor %}
    </nav>
  </header>
  <main>
    {% block content %}{% endblock %}
  </main>
  <footer>
    <p>{{ globals.site.footer_note | default('') }}</p>
  </footer>
</body>
</html>
"#,
    );

    write_text(
        root,
        "templates/blocks/hero.html",
        r#"<section class="block-hero" data-block-id="{{ block.id }}">
  <h1>{{ values.heading | widont }}</h1>
  <p>{{ values.lead }}</p>
  {% if values.cta_label and values.cta_url %}
    <p><a href="{{ values.cta_url }}">{{ values.cta_label }}</a></p>
  {% endif %}
</section>
"#,
    );

    write_text(
        root,
        "templates/blocks/callout.html",
        r#"<aside class="block-callout" data-tone="{{ values.tone | default('info') }}">
  <h2>{{ values.title }}</h2>
  <div>{{ values.body | markdown }}</div>
</aside>
"#,
    );

    write_text(
        root,
        "templates/blocks/feature_grid.html",
        r#"<section class="block-feature-grid">
  <h2>{{ values.heading }}</h2>
  <p>{{ values.summary }}</p>
  <div>{{ values.highlights | markdown }}</div>
</section>
"#,
    );

    write_text(
        root,
        "templates/pages/show.html",
        r#"{% extends "layouts/base.html" %}
{% block content %}
<article>
  {% if ancestors %}
    <nav aria-label="Breadcrumb">
      {% for anc in ancestors %}<a href="{{ anc.uri }}">{{ anc.title }}</a> / {% endfor %}
    </nav>
  {% endif %}
  {% if accent_note %}<p class="eyebrow">{{ accent_note }}</p>{% endif %}
  {{ render_blocks(entry.blocks) }}
  <div class="prose">{{ entry.body_html | safe }}</div>
</article>
{% endblock %}
"#,
    );

    write_text(
        root,
        "templates/articles/index.html",
        r#"{% extends "layouts/base.html" %}
{% block content %}
<section>
  <h1>{{ collection.title }}</h1>
  {% for post in collection('articles', sort='published_at:desc', limit=20) %}
    <article>
      <h2><a href="{{ post.uri }}">{{ post.title }}</a></h2>
      <p>{{ post.excerpt }}</p>
    </article>
  {% endfor %}
</section>
{% endblock %}
"#,
    );

    write_text(
        root,
        "templates/articles/show.html",
        r#"{% extends "layouts/base.html" %}
{% block content %}
<article>
  <header>
    <h1>{{ entry.title | widont }}</h1>
    <p>{{ entry.excerpt }}</p>
    {% if entry.author %}
      <p>By <a href="{{ entry.author.uri }}">{{ entry.author.title }}</a> ({{ entry.author.role }})</p>
    {% endif %}
    {% if entry.tags %}
      <p>{% for tag in entry.tags %}<a href="{{ tag.uri }}">#{{ tag.title }}</a> {% endfor %}</p>
    {% endif %}
  </header>
  {% if entry.featured_image %}
    {{ picture(entry.featured_image, preset='card') }}
  {% endif %}
  {% if entry.blocks %}
    {{ render_blocks(entry.blocks) }}
  {% endif %}
  <div class="prose">{{ entry.body_html | safe }}</div>
  {% if entry.related_articles %}
    <aside>
      <h2>Related Articles</h2>
      <ul>
        {% for rel in entry.related_articles %}
          <li><a href="{{ rel.uri }}">{{ rel.title }}</a></li>
        {% endfor %}
      </ul>
    </aside>
  {% endif %}
</article>
{% endblock %}
"#,
    );

    write_text(
        root,
        "templates/authors/show.html",
        r#"{% extends "layouts/base.html" %}
{% block content %}
<article>
  <h1>{{ entry.title }}</h1>
  <p>{{ entry.role }}</p>
  {% if entry.avatar %}{{ picture(entry.avatar, preset='thumb') }}{% endif %}
  <div>{{ entry.bio | markdown }}</div>
</article>
{% endblock %}
"#,
    );

    write_text(
        root,
        "templates/docs/show.html",
        r#"{% extends "layouts/base.html" %}
{% block content %}
<article>
  <p>{{ entry.section }}</p>
  <h1>{{ entry.title }}</h1>
  <p>{{ entry.summary }}</p>
  {{ render_blocks(entry.blocks) }}
  <div class="prose">{{ entry.body_html | safe }}</div>
</article>
{% endblock %}
"#,
    );

    hero_jpeg
}

fn title_case(slug: &str) -> String {
    slug.split('-')
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

// =============================================================================
// Benchmark Groups
// =============================================================================

fn bench_cold_boot(c: &mut Criterion, rt: &Runtime, corpus: &BenchmarkCorpus) {
    let mut group = c.benchmark_group("cold_boot");
    group.sample_size(10);
    group.warm_up_time(Duration::from_secs(2));
    group.measurement_time(Duration::from_secs(8));
    group.throughput(Throughput::Elements(TOTAL_EXPECTED_ENTRIES as u64));

    group.bench_function(BenchmarkId::new("content_graph_build", TOTAL_EXPECTED_ENTRIES), |b| {
        b.to_async(rt).iter(|| async {
            let graph = ContentGraph::build(&corpus.root, corpus.config.clone())
                .await
                .expect("ContentGraph::build");
            black_box(graph.entries_by_id.len())
        });
    });

    group.bench_function(BenchmarkId::new("content_store_open", TOTAL_EXPECTED_ENTRIES), |b| {
        b.to_async(rt).iter(|| async {
            let store = ContentStore::open(corpus.root.clone(), corpus.config.clone())
                .await
                .expect("ContentStore::open");
            black_box(store.load().entries_by_id.len())
        });
    });

    group.finish();
}

fn bench_uncached_ssr(c: &mut Criterion, corpus: &BenchmarkCorpus) {
    let mut group = c.benchmark_group("uncached_ssr");
    group.sample_size(100);
    group.throughput(Throughput::Elements(1));

    let mut article_cursor = 0usize;
    group.bench_function("article_show_2050_entries", |b| {
        b.iter(|| {
            let uri = &corpus.article_uris[article_cursor % corpus.article_uris.len()];
            article_cursor = article_cursor.wrapping_add(1);
            let (html, etag, _) = render_uncached_ssr(
                &corpus.store,
                &corpus.site_router,
                &corpus.templates,
                uri,
                corpus.fixed_now,
            );
            black_box((html.len(), etag.len()))
        });
    });

    let mut page_cursor = 0usize;
    group.bench_function("structured_page_show_2050_entries", |b| {
        b.iter(|| {
            let uri = &corpus.nested_page_uris[page_cursor % corpus.nested_page_uris.len()];
            page_cursor = page_cursor.wrapping_add(1);
            let (html, etag, _) = render_uncached_ssr(
                &corpus.store,
                &corpus.site_router,
                &corpus.templates,
                uri,
                corpus.fixed_now,
            );
            black_box((html.len(), etag.len()))
        });
    });

    group.bench_function("articles_archive_index_1200_articles", |b| {
        b.iter(|| {
            let (html, etag, _) = render_uncached_ssr(
                &corpus.store,
                &corpus.site_router,
                &corpus.templates,
                "/articles",
                corpus.fixed_now,
            );
            black_box((html.len(), etag.len()))
        });
    });

    group.finish();
}

fn bench_cached_html(c: &mut Criterion, corpus: &BenchmarkCorpus) {
    let mut group = c.benchmark_group("cached_html");
    group.sample_size(100);
    group.throughput(Throughput::Elements(1));

    let quoted_etag = format!("\"{}\"", corpus.cached_article_etag);
    let req_304 = build_if_none_match_request(&corpus.cached_article_uri, &quoted_etag);
    let req_miss_etag = build_if_none_match_request(&corpus.cached_article_uri, "\"stale-etag\"");

    group.bench_function("static_html_cache_hit_200", |b| {
        b.iter(|| {
            let cached = corpus
                .html_cache
                .get_at("default", &corpus.cached_article_uri, corpus.fixed_now)
                .expect("cache hit");
            let matched = if_none_match_matches(&req_miss_etag, &cached.etag);
            black_box((matched, cached.body.len()))
        });
    });

    group.bench_function("static_html_cache_hit_etag_304", |b| {
        b.iter(|| {
            let cached = corpus
                .html_cache
                .get_at("default", &corpus.cached_article_uri, corpus.fixed_now)
                .expect("cache hit");
            let matched = if_none_match_matches(&req_304, &cached.etag);
            debug_assert!(matched);
            black_box(matched)
        });
    });

    let entry_tag = format!("entry:{}", corpus.cached_article_entry_id);
    let template_cached = corpus
        .html_cache
        .get_at("default", &corpus.cached_article_uri, corpus.fixed_now)
        .expect("cached baseline entry");
    group.bench_function("static_html_cache_tag_invalidate_and_reinsert", |b| {
        b.iter(|| {
            let evicted = corpus.html_cache.invalidate_tag(&entry_tag);
            corpus.html_cache.insert(
                "default",
                &corpus.cached_article_uri,
                template_cached.clone(),
            );
            black_box(evicted)
        });
    });

    group.finish();
}

fn bench_sqlite_fts5_search(c: &mut Criterion, rt: &Runtime, corpus: &BenchmarkCorpus) {
    let mut group = c.benchmark_group("sqlite_fts5_search");
    group.sample_size(100);
    group.measurement_time(Duration::from_secs(10));
    group.throughput(Throughput::Elements(1));

    group.bench_function("bm25_ranked_query_2050_entries", |b| {
        b.to_async(rt).iter(|| async {
            let hits = corpus
                .fts_search
                .search("rust architecture benchmark", None, Some("default"), 20)
                .await
                .expect("FTS5 search");
            debug_assert!(!hits.is_empty());
            black_box(hits.len())
        });
    });

    group.bench_function("bm25_collection_scoped_prefix_query", |b| {
        b.to_async(rt).iter(|| async {
            let hits = corpus
                .fts_search
                .search("flatfile replic", Some("articles"), Some("default"), 20)
                .await
                .expect("FTS5 scoped prefix search");
            debug_assert!(!hits.is_empty());
            black_box(hits.len())
        });
    });

    group.finish();
}

fn bench_media_transform(c: &mut Criterion, rt: &Runtime, corpus: &BenchmarkCorpus) {
    let mut group = c.benchmark_group("media_transform");
    group.throughput(Throughput::Bytes(corpus.hero_jpeg_bytes.len() as u64));

    group.sample_size(15);
    group.warm_up_time(Duration::from_secs(1));
    group.measurement_time(Duration::from_secs(5));
    group.bench_function("resize_encode_webp_1600x900_to_800x500", |b| {
        b.iter(|| {
            let decoded = decode_raster_safe(
                &corpus.hero_jpeg_bytes,
                "benchmark-hero.jpg",
                &corpus.config.media,
                HARD_MAX_DECODE_PIXELS,
            )
            .expect("decode hero JPEG");
            let geom = compute_geometry(
                decoded.width(),
                decoded.height(),
                Some(800),
                Some(500),
                MediaFit::Cover,
                [0.5, 0.4],
            );
            let resized = resize_color_correct(decoded, geom).expect("SIMD resize");
            let webp = encode_pixels(&resized, OutputFormat::Webp, 82, None).expect("encode WebP");
            black_box(webp.len())
        });
    });

    group.sample_size(10);
    group.warm_up_time(Duration::from_secs(1));
    group.measurement_time(Duration::from_secs(15));
    group.bench_function("resize_encode_avif_1600x900_to_800x500", |b| {
        b.iter(|| {
            let decoded = decode_raster_safe(
                &corpus.hero_jpeg_bytes,
                "benchmark-hero.jpg",
                &corpus.config.media,
                HARD_MAX_DECODE_PIXELS,
            )
            .expect("decode hero JPEG");
            let geom = compute_geometry(
                decoded.width(),
                decoded.height(),
                Some(800),
                Some(500),
                MediaFit::Cover,
                [0.5, 0.4],
            );
            let resized = resize_color_correct(decoded, geom).expect("SIMD resize");
            let avif = encode_pixels(&resized, OutputFormat::Avif, 70, None).expect("encode AVIF");
            black_box(avif.len())
        });
    });

    group.sample_size(60);
    group.measurement_time(Duration::from_secs(4));
    group.bench_function("transformer_disk_cache_hit_webp", |b| {
        b.to_async(rt).iter(|| async {
            let hit = corpus
                .image_transformer
                .transform_preset("card", "heroes/benchmark-hero.jpg")
                .await
                .expect("warm disk cache hit");
            debug_assert!(hit.cache_hit);
            black_box(hit.bytes.len())
        });
    });

    group.finish();
}

/// Optional empirical percentile summary (`STOKE_BENCH_PERCENTILES=1`) reporting exact p50/p95/p99
/// latencies directly from the release benchmark binary without altering Criterion's statistics.
fn maybe_print_percentile_summary(rt: &Runtime, corpus: &BenchmarkCorpus) {
    if std::env::var("STOKE_BENCH_PERCENTILES").ok().as_deref() != Some("1") {
        return;
    }

    fn report_us(label: &str, mut samples: Vec<u128>) {
        samples.sort_unstable();
        let n = samples.len();
        let p50 = samples[n * 50 / 100] as f64 / 1000.0;
        let p95 = samples[(n * 95 / 100).min(n - 1)] as f64 / 1000.0;
        let p99 = samples[(n * 99 / 100).min(n - 1)] as f64 / 1000.0;
        let max = samples[n - 1] as f64 / 1000.0;
        println!(
            "[STOKE_PERCENTILES] {label:<42} n={n:<4} p50={p50:>7.3}ms p95={p95:>7.3}ms p99={p99:>7.3}ms max={max:>7.3}ms"
        );
    }

    // 1. Cold boot (5 iterations)
    let mut cold_samples = Vec::with_capacity(5);
    for _ in 0..5 {
        let t0 = Instant::now();
        let g = rt
            .block_on(ContentGraph::build(&corpus.root, corpus.config.clone()))
            .expect("cold boot");
        black_box(g.entries_by_id.len());
        cold_samples.push(t0.elapsed().as_micros());
    }
    report_us("cold_boot/content_graph_build_2050", cold_samples);

    // 2. Uncached SSR (400 iterations per workload)
    let mut art_samples = Vec::with_capacity(400);
    for i in 0..400 {
        let uri = &corpus.article_uris[i % corpus.article_uris.len()];
        let t0 = Instant::now();
        let (html, etag, _) = render_uncached_ssr(
            &corpus.store,
            &corpus.site_router,
            &corpus.templates,
            uri,
            corpus.fixed_now,
        );
        black_box((html.len(), etag.len()));
        art_samples.push(t0.elapsed().as_micros());
    }
    report_us("uncached_ssr/article_show_2050", art_samples);

    let mut page_samples = Vec::with_capacity(400);
    for i in 0..400 {
        let uri = &corpus.nested_page_uris[i % corpus.nested_page_uris.len()];
        let t0 = Instant::now();
        let (html, etag, _) = render_uncached_ssr(
            &corpus.store,
            &corpus.site_router,
            &corpus.templates,
            uri,
            corpus.fixed_now,
        );
        black_box((html.len(), etag.len()));
        page_samples.push(t0.elapsed().as_micros());
    }
    report_us("uncached_ssr/structured_page_2050", page_samples);

    let mut idx_samples = Vec::with_capacity(200);
    for _ in 0..200 {
        let t0 = Instant::now();
        let (html, etag, _) = render_uncached_ssr(
            &corpus.store,
            &corpus.site_router,
            &corpus.templates,
            "/articles",
            corpus.fixed_now,
        );
        black_box((html.len(), etag.len()));
        idx_samples.push(t0.elapsed().as_micros());
    }
    report_us("uncached_ssr/articles_archive_1200", idx_samples);

    // 3. Cached HTML hit + 304 check (2,000 iterations)
    let quoted_etag = format!("\"{}\"", corpus.cached_article_etag);
    let req_304 = build_if_none_match_request(&corpus.cached_article_uri, &quoted_etag);
    let mut cache_samples = Vec::with_capacity(2_000);
    for _ in 0..2_000 {
        let t0 = Instant::now();
        let cached = corpus
            .html_cache
            .get_at("default", &corpus.cached_article_uri, corpus.fixed_now)
            .expect("cache hit");
        let matched = if_none_match_matches(&req_304, &cached.etag);
        black_box(matched);
        cache_samples.push(t0.elapsed().as_micros());
    }
    report_us("cached_html/hit_etag_304", cache_samples);

    // 4. SQLite FTS5 Search (400 iterations)
    let mut fts_samples = Vec::with_capacity(400);
    for _ in 0..400 {
        let t0 = Instant::now();
        let hits = rt
            .block_on(corpus.fts_search.search(
                "rust architecture benchmark",
                None,
                Some("default"),
                20,
            ))
            .expect("FTS5 search");
        black_box(hits.len());
        fts_samples.push(t0.elapsed().as_micros());
    }
    report_us("sqlite_fts5_search/bm25_2050_entries", fts_samples);

    // 5. Media transform WebP & AVIF (10 / 5 iterations)
    let mut webp_samples = Vec::with_capacity(10);
    for _ in 0..10 {
        let t0 = Instant::now();
        let decoded = decode_raster_safe(
            &corpus.hero_jpeg_bytes,
            "benchmark-hero.jpg",
            &corpus.config.media,
            HARD_MAX_DECODE_PIXELS,
        )
        .expect("decode");
        let geom = compute_geometry(
            decoded.width(),
            decoded.height(),
            Some(800),
            Some(500),
            MediaFit::Cover,
            [0.5, 0.4],
        );
        let resized = resize_color_correct(decoded, geom).expect("resize");
        let webp = encode_pixels(&resized, OutputFormat::Webp, 82, None).expect("webp");
        black_box(webp.len());
        webp_samples.push(t0.elapsed().as_micros());
    }
    report_us("media_transform/webp_1600x900_to_800x500", webp_samples);

    let mut avif_samples = Vec::with_capacity(5);
    for _ in 0..5 {
        let t0 = Instant::now();
        let decoded = decode_raster_safe(
            &corpus.hero_jpeg_bytes,
            "benchmark-hero.jpg",
            &corpus.config.media,
            HARD_MAX_DECODE_PIXELS,
        )
        .expect("decode");
        let geom = compute_geometry(
            decoded.width(),
            decoded.height(),
            Some(800),
            Some(500),
            MediaFit::Cover,
            [0.5, 0.4],
        );
        let resized = resize_color_correct(decoded, geom).expect("resize");
        let avif = encode_pixels(&resized, OutputFormat::Avif, 70, None).expect("avif");
        black_box(avif.len());
        avif_samples.push(t0.elapsed().as_micros());
    }
    report_us("media_transform/avif_1600x900_to_800x500", avif_samples);
}

fn content_engine_benchmarks(c: &mut Criterion) {
    let rt = Runtime::new().expect("create Tokio runtime for benchmarks");
    let corpus = BenchmarkCorpus::build(&rt);

    bench_cold_boot(c, &rt, &corpus);
    bench_uncached_ssr(c, &corpus);
    bench_cached_html(c, &corpus);
    bench_sqlite_fts5_search(c, &rt, &corpus);
    bench_media_transform(c, &rt, &corpus);

    maybe_print_percentile_summary(&rt, &corpus);
}

criterion_group!(benches, content_engine_benchmarks);
criterion_main!(benches);
