    use std::fs;
    use std::path::Path;
    use std::sync::Arc;

    use chrono::{DateTime, TimeZone, Utc};
    use serde_json::{Value as JsonValue, json};
    use stoke_core::config::StokeConfig;
    use tempfile::TempDir;

    use super::*;
    use crate::cascade::{CascadeRequest, DataCascade};
    use crate::engine::{RenderScope, TemplateEngine, TemplateEngineConfig};
    use crate::filters::{ImageTransformRequest, MediaUrlResolver, ResolvedImageMeta};
    use crate::router::SiteRouter;

    fn write_file(root: &Path, rel: &str, content: &str) {
        let full = root.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(full, content).unwrap();
    }

    struct MockMetaResolver;

    impl MediaUrlResolver for MockMetaResolver {
        fn resolve_url(&self, asset_path: &str, request: &ImageTransformRequest) -> String {
            crate::filters::DefaultMediaUrlResolver.resolve_url(asset_path, request)
        }

        fn resolve_metadata(&self, asset_path: &str) -> Option<ResolvedImageMeta> {
            if asset_path.contains("hero.jpg") {
                Some(ResolvedImageMeta {
                    width: Some(1920),
                    height: Some(1080),
                    alt: Some("Diagram of linear sRGB image pipeline".to_owned()),
                    alt_by_site: None,
                    focal_point: Some([0.5, 0.5]),
                    mime_type: Some("image/jpeg".to_owned()),
                })
            } else if asset_path.contains("logo.png") {
                Some(ResolvedImageMeta {
                    width: Some(512),
                    height: Some(512),
                    alt: Some("Brand logo".to_owned()),
                    alt_by_site: None,
                    focal_point: Some([0.5, 0.5]),
                    mime_type: Some("image/png".to_owned()),
                })
            } else if asset_path.contains("bilingual.jpg") {
                let mut map = indexmap::IndexMap::new();
                map.insert("el".to_owned(), "Εικόνα ήρωα στα ελληνικά".to_owned());
                map.insert("en".to_owned(), "Hero image in English".to_owned());
                Some(ResolvedImageMeta {
                    width: Some(1200),
                    height: Some(630),
                    alt: Some("Εικόνα ήρωα στα ελληνικά".to_owned()),
                    alt_by_site: Some(map),
                    focal_point: Some([0.5, 0.5]),
                    mime_type: Some("image/jpeg".to_owned()),
                })
            } else {
                None
            }
        }

        fn preset_dimensions(&self, preset: &str) -> Option<(Option<u32>, Option<u32>)> {
            if preset == "og" {
                Some((Some(1200), Some(630)))
            } else {
                None
            }
        }
    }

    fn extract_json_ld(html: &str) -> JsonValue {
        let start_tag = "<script type=\"application/ld+json\">";
        let end_tag = "</script>";
        let start = html
            .find(start_tag)
            .expect("expected JSON-LD <script> tag")
            + start_tag.len();
        let end = html[start..]
            .find(end_tag)
            .expect("expected closing </script> tag")
            + start;
        let json_str = &html[start..end];
        serde_json::from_str(json_str).expect("JSON-LD must be valid JSON")
    }

    fn fixed_now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 10, 12, 0, 0).unwrap()
    }

    async fn build_single_site_fixture(dir: &TempDir) -> (Arc<ContentGraph>, TemplateEngine) {
        let config_yaml = r#"
brand:
  name: Stoke Journal
  cp_prefix: /admin
sites:
  - handle: default
    name: Stoke Journal
    locale: en-US
    url_prefix: /
    url: https://example.com
    default: true
"#;
        let config = StokeConfig::load_from_str(config_yaml).unwrap();

        write_file(
            dir.path(),
            "content/collections/pages/collection.yaml",
            "title: Pages\nroute: /{slug}\ndated: false\n",
        );
        write_file(
            dir.path(),
            "content/collections/articles/collection.yaml",
            "title: Articles\nroute: /articles/{slug}\ndated: true\ntaxonomies:\n  - tags\n",
        );
        write_file(
            dir.path(),
            "content/collections/authors/collection.yaml",
            "title: Authors\nroute: /authors/{slug}\ndated: false\n",
        );
        write_file(
            dir.path(),
            "content/taxonomies/tags/taxonomy.yaml",
            "title: Tags\nroute: /tags/{slug}\n",
        );
        write_file(
            dir.path(),
            "content/taxonomies/tags/rust.yaml",
            "id: tag-rust\nslug: rust\ntitle: Rust\n",
        );
        write_file(
            dir.path(),
            "content/globals/seo.yaml",
            "default_description: Fast, flat-file publishing built in Rust.\ndefault_og_image: brand/default-og.jpg\n",
        );
        write_file(
            dir.path(),
            "content/collections/authors/ada.md",
            "---\nid: author-ada\nslug: ada\ntitle: Ada Lovelace\nstatus: published\n---\n",
        );
        write_file(
            dir.path(),
            "content/collections/pages/home.md",
            "---\nid: page-home\nslug: home\ntitle: Stoke Journal\nstatus: published\nupdated_at: 2026-12-07T14:30:00Z\n---\n",
        );
        write_file(
            dir.path(),
            "content/collections/pages/about.md",
            "---\nid: page-about\nslug: about\ntitle: About Us\nstatus: published\nupdated_at: 2026-12-07T14:30:00Z\n---\nWe build **fast** flat-file publishing tools in pure Rust for independent teams.\n",
        );
        write_file(
            dir.path(),
            "content/collections/articles/2026-12-01.pure-rust-images.md",
            r#"---
id: art-1
slug: pure-rust-images
title: Pure-Rust Image Pipelines
status: published
published_at: 2026-12-01T09:00:00Z
updated_at: 2026-12-07T14:30:00Z
featured_image: articles/hero.jpg
author: author-ada
tags:
  - rust
---
Color-correct linear resizing and AVIF/WebP delivery without C FFI.
"#,
        );
        write_file(
            dir.path(),
            "content/collections/articles/2026-12-05.draft-post.md",
            r#"---
id: art-draft
slug: draft-post
title: Secret Draft
status: draft
published_at: 2026-12-05T09:00:00Z
updated_at: 2026-12-05T09:00:00Z
---
Draft content should never be indexed.
"#,
        );
        write_file(
            dir.path(),
            "content/collections/articles/2026-12-20.future-post.md",
            r#"---
id: art-future
slug: future-post
title: Scheduled Future Post
status: published
published_at: 2026-12-20T09:00:00Z
updated_at: 2026-12-05T09:00:00Z
---
Future content should not be indexed yet.
"#,
        );
        write_file(
            dir.path(),
            "content/collections/articles/2026-12-02.hidden-post.md",
            r#"---
id: art-noindex
slug: hidden-post
title: Hidden Post
status: published
published_at: 2026-12-02T09:00:00Z
updated_at: 2026-12-02T09:00:00Z
seo_noindex: true
---
Noindex post.
"#,
        );
        write_file(
            dir.path(),
            "content/collections/articles/2026-12-03.syndicated.md",
            r#"---
id: art-syndicated
slug: syndicated
title: Syndicated Article
status: published
published_at: 2026-12-03T09:00:00Z
updated_at: 2026-12-03T09:00:00Z
seo_title: Custom SEO Title
seo_description: Custom SEO description override.
seo_canonical: https://partner.example.org/original-post
---
Body text.
"#,
        );

        let mut graph = ContentGraph::build(dir.path(), config).await.unwrap();
        // Map `home` entry to `/` as a typical homepage entry.
        if let Some(home_arc) = graph.entries_by_id.get_mut("page-home") {
            Arc::make_mut(home_arc).uri = Some("/".to_owned());
        }
        graph
            .entries_by_uri
            .insert(("default".to_owned(), "/".to_owned()), "page-home".to_owned());

        write_file(dir.path(), "templates/head.html", "{{ seo_head() }}");
        write_file(
            dir.path(),
            "templates/head_override.html",
            "{{ seo_head(title='Override Title', description='Override Desc', noindex=true) }}",
        );

        let engine = TemplateEngine::with_config(
            dir.path().join("templates"),
            TemplateEngineConfig::default().with_media_resolver(Arc::new(MockMetaResolver)),
        )
        .unwrap();

        (Arc::new(graph), engine)
    }

    async fn build_multi_site_fixture(dir: &TempDir) -> (Arc<ContentGraph>, TemplateEngine) {
        let config_yaml = r#"
sites:
  - handle: en
    name: Stoke Journal
    locale: en_us
    url_prefix: /
    url: https://example.com
    default: true
  - handle: fr
    name: Journal Stoke
    locale: fr_fr
    url_prefix: /fr
    url: https://example.com
    fallback_site: en
  - handle: de
    name: Stoke Magazin
    locale: de
    url_prefix: /
    url: https://de.example.com
    fallback_site: en
"#;
        let config = StokeConfig::load_from_str(config_yaml).unwrap();

        write_file(
            dir.path(),
            "content/collections/articles/collection.yaml",
            "title: Articles\nroute: /articles/{slug}\ndated: true\nsites:\n  - en\n  - fr\n  - de\n",
        );
        write_file(
            dir.path(),
            "content/collections/articles/en/2026-12-01.rust-seo.md",
            r#"---
id: art-en
slug: rust-seo
title: Rust SEO Guide
status: published
published_at: 2026-12-01T09:00:00Z
updated_at: 2026-12-07T14:30:00Z
---
English guide.
"#,
        );
        write_file(
            dir.path(),
            "content/collections/articles/fr/2026-12-01.guide-seo-rust.md",
            r#"---
id: art-fr
origin_id: art-en
slug: guide-seo-rust
title: Guide SEO Rust
status: published
published_at: 2026-12-01T09:00:00Z
updated_at: 2026-12-08T10:00:00Z
---
Guide français.
"#,
        );
        write_file(
            dir.path(),
            "content/collections/articles/de/2026-12-01.rust-seo-de.md",
            r#"---
id: art-de
origin_id: art-en
slug: rust-seo-de
title: Rust SEO Leitfaden
status: draft
published_at: 2026-12-01T09:00:00Z
updated_at: 2026-12-08T10:00:00Z
---
German draft must be excluded from hreflang and sitemap.
"#,
        );

        let graph = ContentGraph::build(dir.path(), config).await.unwrap();
        write_file(dir.path(), "templates/head.html", "{{ seo_head() }}");
        let engine = TemplateEngine::with_config(
            dir.path().join("templates"),
            TemplateEngineConfig::default().with_media_resolver(Arc::new(MockMetaResolver)),
        )
        .unwrap();

        (Arc::new(graph), engine)
    }

    #[test]
    fn serialize_json_ld_safe_neutralizes_script_breakout_and_comment_injection() {
        let payload = json!({
            "headline": "Hello </script><script>alert(1)</script> <!-- comment --> & \u{2028}\u{2029}"
        });
        let safe = serialize_json_ld_safe(&payload).unwrap();
        assert!(!safe.contains("</script>"));
        assert!(!safe.contains("<!--"));
        assert!(!safe.contains('<'));
        assert!(!safe.contains('>'));
        assert!(!safe.contains('&'));
        assert!(!safe.contains('\u{2028}'));
        assert!(!safe.contains('\u{2029}'));
        assert!(safe.contains("\\u003c/script\\u003e"));
        assert!(safe.contains("\\u003c!--"));
        assert!(safe.contains("\\u0026"));
        assert!(safe.contains("\\u2028"));
        assert!(safe.contains("\\u2029"));

        // Must round-trip back to the exact original string through any RFC 8259 JSON parser.
        let decoded: JsonValue = serde_json::from_str(&safe).unwrap();
        assert_eq!(decoded, payload);
    }

    #[test]
    fn bcp47_and_og_locale_normalization_handles_underscores_and_scripts() {
        assert_eq!(normalize_bcp47_locale("en_us"), "en-US");
        assert_eq!(normalize_bcp47_locale("EN-gb"), "en-GB");
        assert_eq!(normalize_bcp47_locale("fr"), "fr");
        assert_eq!(normalize_bcp47_locale("zh_hans_cn"), "zh-Hans-CN");
        assert_eq!(format_og_locale("en-US"), "en_US");
        assert_eq!(format_og_locale("fr"), "fr");
    }

    #[tokio::test]
    async fn dated_entry_emits_full_og_twitter_rss_and_2026_blogposting_json_ld() {
        let dir = TempDir::new().unwrap();
        let (graph, engine) = build_single_site_fixture(&dir).await;
        let now = fixed_now();

        let resolved = SiteRouter::resolve_at(
            &graph,
            "example.com",
            "/articles/pure-rust-images",
            false,
            now,
        );
        let req = CascadeRequest::from_uri("example.com", "/articles/pure-rust-images?utm_source=x");
        let cascade = DataCascade::assemble_with_options(
            &stoke_core::augment::Augmenter::new(&graph),
            &resolved,
            &req,
            false,
            now,
        );
        let scope = RenderScope::new(Arc::clone(&graph), "default", "/articles/pure-rust-images")
            .with_now(now);

        let html = engine
            .render_with_graph("head.html", cascade.to_minijinja_value(), scope)
            .unwrap();

        // Title, description, canonical (query params stripped), NO robots noindex, NO hreflang (single site)
        assert!(html.contains("<title>Pure-Rust Image Pipelines — Stoke Journal</title>"));
        assert!(html.contains(
            "<meta name=\"description\" content=\"Color-correct linear resizing and AVIF/WebP delivery without C FFI.\">"
        ));
        assert!(html.contains(
            "<link rel=\"canonical\" href=\"https://example.com/articles/pure-rust-images\">"
        ));
        assert!(!html.contains("noindex"));
        assert!(!html.contains("hreflang"));

        // Open Graph + og:image 1200x630 JPEG + article metadata
        assert!(html.contains("<meta property=\"og:site_name\" content=\"Stoke Journal\">"));
        assert!(html.contains("<meta property=\"og:locale\" content=\"en_US\">"));
        assert!(html.contains("<meta property=\"og:type\" content=\"article\">"));
        assert!(html.contains(
            "<meta property=\"og:image\" content=\"https://example.com/img/og/articles/hero.jpg\">"
        ));
        assert!(html.contains("<meta property=\"og:image:type\" content=\"image/jpeg\">"));
        assert!(html.contains("<meta property=\"og:image:width\" content=\"1200\">"));
        assert!(html.contains("<meta property=\"og:image:height\" content=\"630\">"));
        assert!(html.contains(
            "<meta property=\"og:image:alt\" content=\"Diagram of linear sRGB image pipeline\">"
        ));
        assert!(html.contains(
            "<meta property=\"article:published_time\" content=\"2026-12-01T09:00:00Z\">"
        ));
        assert!(html.contains(
            "<meta property=\"article:modified_time\" content=\"2026-12-07T14:30:00Z\">"
        ));
        assert!(html.contains("<meta property=\"article:tag\" content=\"Rust\">"));

        // Twitter summary_large_image
        assert!(html.contains("<meta name=\"twitter:card\" content=\"summary_large_image\">"));
        assert!(html.contains(
            "<meta name=\"twitter:image\" content=\"https://example.com/img/og/articles/hero.jpg\">"
        ));

        // RSS autodiscovery (only dated collection `articles`, NOT `pages` or `authors`)
        assert!(html.contains(
            "<link rel=\"alternate\" type=\"application/rss+xml\" title=\"Stoke Journal — Articles\" href=\"https://example.com/rss/articles.xml\">"
        ));
        assert!(!html.contains("/rss/pages.xml"));

        // JSON-LD 2026 @graph validation
        let ld = extract_json_ld(&html);
        assert_eq!(ld["@context"], "https://schema.org");
        let graph_nodes = ld["@graph"].as_array().unwrap();
        let types: Vec<&str> = graph_nodes
            .iter()
            .filter_map(|n| n["@type"].as_str())
            .collect();
        assert_eq!(
            types,
            vec!["Organization", "WebSite", "BreadcrumbList", "WebPage", "BlogPosting"]
        );

        // Ensure zero deprecated 2023-2026 schema types or SearchAction
        let ld_raw = serde_json::to_string(&ld).unwrap();
        for forbidden in [
            "SearchAction",
            "potentialAction",
            "FAQPage",
            "HowTo",
            "SpecialAnnouncement",
            "ClaimReview",
            "CourseInfo",
            "BookActions",
            "EstimatedSalary",
            "LearningVideo",
            "VehicleListing",
            "PracticeProblems",
        ] {
            assert!(!ld_raw.contains(forbidden), "forbidden schema {forbidden} found");
        }

        let article_node = &graph_nodes[4];
        assert_eq!(article_node["headline"], "Pure-Rust Image Pipelines");
        assert_eq!(article_node["image"]["width"], 1200);
        assert_eq!(article_node["image"]["height"], 630);
        assert_eq!(article_node["author"]["name"], "Ada Lovelace");
        assert_eq!(article_node["author"]["url"], "https://example.com/authors/ada");
    }

    #[tokio::test]
    async fn homepage_omits_duplicate_site_suffix_and_emits_website_org_webpage() {
        let dir = TempDir::new().unwrap();
        let (graph, engine) = build_single_site_fixture(&dir).await;
        let now = fixed_now();

        let resolved = SiteRouter::resolve_at(&graph, "example.com", "/", false, now);
        let req = CascadeRequest::from_uri("example.com", "/");
        let cascade = DataCascade::assemble_with_options(
            &stoke_core::augment::Augmenter::new(&graph),
            &resolved,
            &req,
            false,
            now,
        );
        let scope = RenderScope::new(Arc::clone(&graph), "default", "/").with_now(now);

        let html = engine
            .render_with_graph("head.html", cascade.to_minijinja_value(), scope)
            .unwrap();

        assert!(html.contains("<title>Stoke Journal</title>"));
        assert!(!html.contains("Stoke Journal — Stoke Journal"));
        assert!(html.contains("<meta property=\"og:type\" content=\"website\">"));

        let ld = extract_json_ld(&html);
        let types: Vec<&str> = ld["@graph"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|n| n["@type"].as_str())
            .collect();
        assert_eq!(types, vec!["Organization", "WebSite", "WebPage"]);
    }

    #[tokio::test]
    async fn seo_fieldset_overrides_and_unsafe_canonical_rejection() {
        let dir = TempDir::new().unwrap();
        let (graph, engine) = build_single_site_fixture(&dir).await;
        let now = fixed_now();

        let resolved = SiteRouter::resolve_at(&graph, "example.com", "/articles/syndicated", false, now);
        let req = CascadeRequest::from_uri("example.com", "/articles/syndicated");
        let cascade = DataCascade::assemble_with_options(
            &stoke_core::augment::Augmenter::new(&graph),
            &resolved,
            &req,
            false,
            now,
        );
        let scope = RenderScope::new(Arc::clone(&graph), "default", "/articles/syndicated").with_now(now);

        let html = engine
            .render_with_graph("head.html", cascade.to_minijinja_value(), scope)
            .unwrap();

        assert!(html.contains("<title>Custom SEO Title</title>"));
        assert!(html.contains("<meta property=\"og:title\" content=\"Custom SEO Title\">"));
        assert!(html.contains("<meta name=\"twitter:title\" content=\"Custom SEO Title\">"));
        assert!(html.contains("<meta name=\"description\" content=\"Custom SEO description override.\">"));
        assert!(html.contains(
            "<link rel=\"canonical\" href=\"https://partner.example.org/original-post\">"
        ));

        // Unsafe `javascript:` canonical passed via kwargs must be ignored, falling back to absolute self URL.
        write_file(
            dir.path(),
            "templates/unsafe_canon.html",
            "{{ seo_head(canonical='javascript:alert(1)') }}",
        );
        engine.reload().unwrap();
        let unsafe_html = engine
            .render_with_graph(
                "unsafe_canon.html",
                minijinja::context! {
                    site => minijinja::context! { name => "Stoke", url => "https://example.com", locale => "en", url_prefix => "/" },
                    request => minijinja::context! { matched_path => "/safe-page" },
                },
                RenderScope::new(Arc::clone(&graph), "default", "/safe-page").with_now(now),
            )
            .unwrap();
        assert!(!unsafe_html.contains("javascript:"));
        assert!(unsafe_html.contains("<link rel=\"canonical\" href=\"https://example.com/safe-page\">"));
    }

    #[tokio::test]
    async fn draft_preview_noindex_future_and_error_pages_emit_robots_noindex() {
        let dir = TempDir::new().unwrap();
        let (graph, engine) = build_single_site_fixture(&dir).await;
        let now = fixed_now();

        // 1. Draft entry rendered with include_drafts=true
        let draft_match = SiteRouter::resolve_at(&graph, "example.com", "/articles/draft-post", true, now);
        let req = CascadeRequest::from_uri("example.com", "/articles/draft-post");
        let cascade = DataCascade::assemble_with_options(
            &stoke_core::augment::Augmenter::new(&graph),
            &draft_match,
            &req,
            true,
            now,
        );
        let draft_html = engine
            .render_with_graph(
                "head.html",
                cascade.to_minijinja_value(),
                RenderScope::new(Arc::clone(&graph), "default", "/articles/draft-post")
                    .with_include_drafts(true)
                    .with_now(now),
            )
            .unwrap();
        assert!(draft_html.contains("<meta name=\"robots\" content=\"noindex, nofollow\">"));

        // 2. Entry with `seo_noindex: true`
        let hidden_match = SiteRouter::resolve_at(&graph, "example.com", "/articles/hidden-post", false, now);
        let hidden_cascade = DataCascade::assemble_with_options(
            &stoke_core::augment::Augmenter::new(&graph),
            &hidden_match,
            &CascadeRequest::from_uri("example.com", "/articles/hidden-post"),
            false,
            now,
        );
        let hidden_html = engine
            .render_with_graph(
                "head.html",
                hidden_cascade.to_minijinja_value(),
                RenderScope::new(Arc::clone(&graph), "default", "/articles/hidden-post").with_now(now),
            )
            .unwrap();
        assert!(hidden_html.contains("<meta name=\"robots\" content=\"noindex, nofollow\">"));

        // 3. Preview state (`is_preview: true`) and 404 error (`http_status: 404`)
        let preview_html = engine
            .render_template(
                "head.html",
                minijinja::context! {
                    site => minijinja::context! { name => "Stoke", url => "https://example.com", locale => "en", url_prefix => "/" },
                    is_preview => true,
                },
            )
            .unwrap();
        assert!(preview_html.contains("<meta name=\"robots\" content=\"noindex, nofollow\">"));

        let err_html = engine
            .render_template(
                "head.html",
                minijinja::context! {
                    site => minijinja::context! { name => "Stoke", url => "https://example.com", locale => "en", url_prefix => "/" },
                    http_status => 404,
                },
            )
            .unwrap();
        assert!(err_html.contains("<meta name=\"robots\" content=\"noindex, nofollow\">"));
        assert!(!err_html.contains("application/ld+json"));

        // 4. Twitter card downgrades to `summary` when no image exists
        assert!(err_html.contains("<meta name=\"twitter:card\" content=\"summary\">"));
        assert!(!err_html.contains("og:image"));
    }

    #[tokio::test]
    async fn taxonomy_and_collection_archives_emit_collection_page_json_ld() {
        let dir = TempDir::new().unwrap();
        let (graph, engine) = build_single_site_fixture(&dir).await;
        let now = fixed_now();

        let resolved = SiteRouter::resolve_at(&graph, "example.com", "/tags/rust", false, now);
        let req = CascadeRequest::from_uri("example.com", "/tags/rust");
        let cascade = DataCascade::assemble_with_options(
            &stoke_core::augment::Augmenter::new(&graph),
            &resolved,
            &req,
            false,
            now,
        );
        let html = engine
            .render_with_graph(
                "head.html",
                cascade.to_minijinja_value(),
                RenderScope::new(Arc::clone(&graph), "default", "/tags/rust").with_now(now),
            )
            .unwrap();

        assert!(html.contains("<title>Rust — Stoke Journal</title>"));
        let ld = extract_json_ld(&html);
        let types: Vec<&str> = ld["@graph"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|n| n["@type"].as_str())
            .collect();
        assert_eq!(types, vec!["WebSite", "BreadcrumbList", "CollectionPage"]);
    }

    #[tokio::test]
    async fn multi_site_reciprocal_hreflang_and_sitemap_exclude_draft_siblings() {
        let dir = TempDir::new().unwrap();
        let (graph, engine) = build_multi_site_fixture(&dir).await;
        let now = fixed_now();

        // EN page: emits en-US, fr-FR, x-default (pointing to en), og:locale:alternate fr_FR, and excludes draft DE
        let en_match = SiteRouter::resolve_at(&graph, "example.com", "/articles/rust-seo", false, now);
        let en_cascade = DataCascade::assemble_with_options(
            &stoke_core::augment::Augmenter::new(&graph),
            &en_match,
            &CascadeRequest::from_uri("example.com", "/articles/rust-seo"),
            false,
            now,
        );
        let en_html = engine
            .render_with_graph(
                "head.html",
                en_cascade.to_minijinja_value(),
                RenderScope::new(Arc::clone(&graph), "en", "/articles/rust-seo").with_now(now),
            )
            .unwrap();

        assert!(en_html.contains(
            "<link rel=\"alternate\" hreflang=\"en-US\" href=\"https://example.com/articles/rust-seo\">"
        ));
        assert!(en_html.contains(
            "<link rel=\"alternate\" hreflang=\"fr-FR\" href=\"https://example.com/fr/articles/guide-seo-rust\">"
        ));
        assert!(en_html.contains(
            "<link rel=\"alternate\" hreflang=\"x-default\" href=\"https://example.com/articles/rust-seo\">"
        ));
        assert!(en_html.contains("<meta property=\"og:locale:alternate\" content=\"fr_FR\">"));
        assert!(!en_html.contains("de.example.com"));

        // FR page: exact reciprocal links back to EN + self FR + x-default EN
        let fr_match = SiteRouter::resolve_at(&graph, "example.com", "/fr/articles/guide-seo-rust", false, now);
        let fr_cascade = DataCascade::assemble_with_options(
            &stoke_core::augment::Augmenter::new(&graph),
            &fr_match,
            &CascadeRequest::from_uri("example.com", "/fr/articles/guide-seo-rust"),
            false,
            now,
        );
        let fr_html = engine
            .render_with_graph(
                "head.html",
                fr_cascade.to_minijinja_value(),
                RenderScope::new(Arc::clone(&graph), "fr", "/articles/guide-seo-rust").with_now(now),
            )
            .unwrap();

        assert!(fr_html.contains(
            "<link rel=\"alternate\" hreflang=\"en-US\" href=\"https://example.com/articles/rust-seo\">"
        ));
        assert!(fr_html.contains(
            "<link rel=\"alternate\" hreflang=\"fr-FR\" href=\"https://example.com/fr/articles/guide-seo-rust\">"
        ));
        assert!(fr_html.contains(
            "<link rel=\"alternate\" hreflang=\"x-default\" href=\"https://example.com/articles/rust-seo\">"
        ));
        assert!(fr_html.contains("<meta property=\"og:locale:alternate\" content=\"en_US\">"));
        assert!(!fr_html.contains("de.example.com"));

        // Draft DE preview page: emits ZERO hreflang links + noindex
        let de_match = SiteRouter::resolve_at(&graph, "de.example.com", "/articles/rust-seo-de", true, now);
        let de_cascade = DataCascade::assemble_with_options(
            &stoke_core::augment::Augmenter::new(&graph),
            &de_match,
            &CascadeRequest::from_uri("de.example.com", "/articles/rust-seo-de"),
            true,
            now,
        );
        let de_html = engine
            .render_with_graph(
                "head.html",
                de_cascade.to_minijinja_value(),
                RenderScope::new(Arc::clone(&graph), "de", "/articles/rust-seo-de")
                    .with_include_drafts(true)
                    .with_now(now),
            )
            .unwrap();
        assert!(de_html.contains("<meta name=\"robots\" content=\"noindex, nofollow\">"));
        assert!(!de_html.contains("rel=\"alternate\" hreflang="));

        // Sitemap mirrors exact reciprocal xhtml:link alternates and omits draft DE
        let sitemap = generate_sitemap_xml(&graph, now);
        assert!(sitemap.contains("xmlns:xhtml=\"http://www.w3.org/1999/xhtml\""));
        assert!(sitemap.contains("<loc>https://example.com/articles/rust-seo</loc>"));
        assert!(sitemap.contains("<loc>https://example.com/fr/articles/guide-seo-rust</loc>"));
        assert!(sitemap.contains(
            "<xhtml:link rel=\"alternate\" hreflang=\"fr-FR\" href=\"https://example.com/fr/articles/guide-seo-rust\" />"
        ));
        assert!(sitemap.contains(
            "<xhtml:link rel=\"alternate\" hreflang=\"x-default\" href=\"https://example.com/articles/rust-seo\" />"
        ));
        assert!(!sitemap.contains("rust-seo-de"));
        assert!(!sitemap.contains("<priority>"));
        assert!(!sitemap.contains("<changefreq>"));
    }

    #[tokio::test]
    async fn sitemap_robots_and_rss_generators_enforce_visibility_and_ordering() {
        let dir = TempDir::new().unwrap();
        let (graph, _) = build_single_site_fixture(&dir).await;
        let now = fixed_now();

        // Sitemap excludes draft, future, seo_noindex, and external seo_canonical
        let sitemap = generate_sitemap_xml(&graph, now);
        assert!(sitemap.contains("<loc>https://example.com/articles/pure-rust-images</loc>"));
        assert!(sitemap.contains("<loc>https://example.com/about</loc>"));
        assert!(!sitemap.contains("draft-post"));
        assert!(!sitemap.contains("future-post"));
        assert!(!sitemap.contains("hidden-post"));
        assert!(!sitemap.contains("syndicated"));
        assert!(!sitemap.contains("<priority>"));
        assert!(!sitemap.contains("<changefreq>"));
        assert!(!sitemap.contains("xhtml:link"));

        // Robots reflects custom `cp_prefix: /admin`
        let robots = generate_robots_txt(&graph.config);
        assert!(robots.contains("Disallow: /admin/\n"));
        assert!(robots.contains("Disallow: /api/\n"));
        assert!(robots.contains("Allow: /img/\n"));
        assert!(robots.contains("Sitemap: https://example.com/sitemap.xml\n"));

        // RSS returns None for non-dated or unknown collections
        assert!(generate_rss_xml(&graph, "pages", None, now).is_none());
        assert!(generate_rss_xml(&graph, "nonexistent", None, now).is_none());

        // RSS for dated `articles` includes published non-noindex items in published_at DESC order
        let rss = generate_rss_xml(&graph, "articles", None, now).unwrap();
        assert!(rss.contains("xmlns:atom=\"http://www.w3.org/2005/Atom\""));
        assert!(rss.contains(
            "<atom:link href=\"https://example.com/rss/articles.xml\" rel=\"self\" type=\"application/rss+xml\" />"
        ));
        assert!(rss.contains("<title>Syndicated Article</title>"));
        assert!(rss.contains("<title>Pure-Rust Image Pipelines</title>"));
        assert!(!rss.contains("Secret Draft"));
        assert!(!rss.contains("Scheduled Future Post"));
        assert!(!rss.contains("Hidden Post"));

        // Verify newest (`syndicated`, 2026-12-03) appears before older (`pure-rust-images`, 2026-12-01)
        let pos_new = rss.find("Syndicated Article").unwrap();
        let pos_old = rss.find("Pure-Rust Image Pipelines").unwrap();
        assert!(pos_new < pos_old);
    }

    #[tokio::test]
    async fn xss_in_entry_title_and_description_is_escaped_in_attrs_and_json_ld() {
        let dir = TempDir::new().unwrap();
        let (graph, engine) = build_single_site_fixture(&dir).await;
        let now = fixed_now();

        let malicious_title = r#"XSS "quote" </script><script>alert(1)</script>"#;
        let html = engine
            .render_with_graph(
                "head.html",
                minijinja::context! {
                    site => minijinja::context! { name => "Stoke", url => "https://example.com", locale => "en", url_prefix => "/" },
                    entry => minijinja::context! {
                        id => "xss-1",
                        slug => "xss",
                        uri => "/xss",
                        title => malicious_title,
                        status => "published",
                        seo_description => "Desc <!-- comment --> & \"quotes\"",
                    },
                    request => minijinja::context! { matched_path => "/xss" },
                },
                RenderScope::new(Arc::clone(&graph), "default", "/xss").with_now(now),
            )
            .unwrap();

        assert!(!html.contains("<script>alert(1)</script>"));
        assert!(html.contains("&lt;/script&gt;&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(html.contains("&quot;quote&quot;"));

        let ld = extract_json_ld(&html);
        let webpage = ld["@graph"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["@type"] == "WebPage")
            .unwrap();
        assert!(webpage["name"].as_str().unwrap().contains(malicious_title));
    }

    #[tokio::test]
    async fn image_fallback_precedence_external_url_and_no_double_prefix() {
        let dir = TempDir::new().unwrap();
        let (graph, engine) = build_single_site_fixture(&dir).await;
        let now = fixed_now();

        // 1. Explicit `seo_image` beats `featured_image`, `image`, and `globals.seo.default_og_image`.
        let local_html = engine
            .render_with_graph(
                "head.html",
                minijinja::context! {
                    site => minijinja::context! { name => "Stoke", url => "https://example.com", locale => "en", url_prefix => "/" },
                    entry => minijinja::context! {
                        id => "img-local",
                        slug => "img-local",
                        uri => "/img-local",
                        title => "Local Image Test",
                        status => "published",
                        seo_image => "articles/hero.jpg",
                        featured_image => "other/featured.jpg",
                    },
                    request => minijinja::context! { matched_path => "/img-local" },
                },
                RenderScope::new(Arc::clone(&graph), "default", "/img-local").with_now(now),
            )
            .unwrap();
        assert!(local_html.contains(
            "<meta property=\"og:image\" content=\"https://example.com/img/og/articles/hero.jpg\">"
        ));
        assert!(local_html.contains("<meta property=\"og:image:type\" content=\"image/jpeg\">"));
        assert!(local_html.contains("<meta property=\"og:image:width\" content=\"1200\">"));
        assert!(local_html.contains("<meta property=\"og:image:height\" content=\"630\">"));

        // 2. External `https://` URL is emitted directly without double-prefixing.
        let ext_html = engine
            .render_with_graph(
                "head.html",
                minijinja::context! {
                    site => minijinja::context! { name => "Stoke", url => "https://example.com", locale => "en", url_prefix => "/" },
                    entry => minijinja::context! {
                        id => "img-ext",
                        slug => "img-ext",
                        uri => "/img-ext",
                        title => "External Image Test",
                        status => "published",
                        seo_image => "https://cdn.example.net/social/banner.jpg",
                    },
                    request => minijinja::context! { matched_path => "/img-ext" },
                },
                RenderScope::new(Arc::clone(&graph), "default", "/img-ext").with_now(now),
            )
            .unwrap();
        assert!(ext_html.contains(
            "<meta property=\"og:image\" content=\"https://cdn.example.net/social/banner.jpg\">"
        ));
        assert!(!ext_html.contains("example.comhttps://"));
        assert!(ext_html.contains("<meta name=\"twitter:card\" content=\"summary_large_image\">"));
    }

    #[tokio::test]
    async fn non_dated_inner_page_uses_structured_ancestors_and_truncates_long_body_to_160_chars() {
        let dir = TempDir::new().unwrap();
        let (graph, engine) = build_single_site_fixture(&dir).await;
        let now = fixed_now();

        let long_body = "<p>Rust is a systems programming language focused on safety, speed, and concurrency. It achieves memory safety without garbage collection and empowers developers to build reliable and efficient software at scale across web backends and embedded devices.</p>";
        let html = engine
            .render_with_graph(
                "head.html",
                minijinja::context! {
                    site => minijinja::context! { name => "Stoke Journal", url => "https://example.com", locale => "en", url_prefix => "/" },
                    ancestors => vec![
                        minijinja::context! { title => "Docs", uri => "/docs" },
                        minijinja::context! { title => "Guides", uri => "/docs/guides" },
                    ],
                    entry => minijinja::context! {
                        id => "doc-1",
                        slug => "getting-started",
                        uri => "/docs/guides/getting-started",
                        title => "Getting Started",
                        status => "published",
                        body_markdown => long_body,
                    },
                    request => minijinja::context! { matched_path => "/docs/guides/getting-started" },
                },
                RenderScope::new(Arc::clone(&graph), "default", "/docs/guides/getting-started")
                    .with_now(now),
            )
            .unwrap();

        let ld = extract_json_ld(&html);
        let nodes = ld["@graph"].as_array().unwrap();
        let types: Vec<&str> = nodes.iter().filter_map(|n| n["@type"].as_str()).collect();
        assert_eq!(types, vec!["Organization", "WebSite", "BreadcrumbList", "WebPage"]);

        let crumbs = nodes[2]["itemListElement"].as_array().unwrap();
        assert_eq!(crumbs.len(), 4);
        assert_eq!(crumbs[0]["name"], "Home");
        assert_eq!(crumbs[1]["name"], "Docs");
        assert_eq!(crumbs[1]["item"], "https://example.com/docs");
        assert_eq!(crumbs[2]["name"], "Guides");
        assert_eq!(crumbs[2]["item"], "https://example.com/docs/guides");
        assert_eq!(crumbs[3]["name"], "Getting Started");
        assert!(crumbs[3].get("item").is_none());

        let desc = nodes[3]["description"].as_str().unwrap();
        assert!(desc.chars().count() <= 160, "description too long: {}", desc.chars().count());
        assert!(desc.ends_with("..."));
        assert!(!desc.contains("<p>"));
    }

    #[tokio::test]
    async fn rss_escapes_cdata_end_sequence_and_caps_at_50_items() {
        let dir = TempDir::new().unwrap();
        let config = StokeConfig::load_from_str(
            r#"
sites:
  - handle: default
    name: Stoke Blog
    locale: en
    url_prefix: /
    url: https://blog.example.com
    default: true
"#,
        )
        .unwrap();
        write_file(
            dir.path(),
            "content/collections/posts/collection.yaml",
            "title: Posts\nroute: /posts/{slug}\ndated: true\n",
        );

        for i in 1..=55 {
            let day = (i % 28) + 1;
            let month = if i <= 28 { 10 } else { 11 };
            write_file(
                dir.path(),
                &format!("content/collections/posts/2026-{month:02}-{day:02}.post-{i:02}.md"),
                &format!(
                    "---\nid: post-{i:02}\nslug: post-{i:02}\ntitle: Post {i:02} & <News>\nstatus: published\npublished_at: 2026-{month:02}-{day:02}T10:00:00Z\nupdated_at: 2026-{month:02}-{day:02}T10:00:00Z\n---\nSummary with ]]> sequence and <script>alert(1)</script>.\n"
                ),
            );
        }

        let graph = ContentGraph::build(dir.path(), config).await.unwrap();
        let rss = generate_rss_xml(&graph, "posts", None, fixed_now()).unwrap();
        assert_eq!(rss.matches("<item>").count(), 50);
        assert!(!rss.contains("]]>"));
        assert!(!rss.contains("<script>"));
        assert!(rss.contains("&amp; &lt;News&gt;"));
    }

    #[tokio::test]
    async fn strip_html_tags_and_descriptions_preserve_literal_less_than_comparisons() {
        // Finding #3: literal `<` comparisons in plain text must never be truncated.
        assert_eq!(
            collapse_whitespace(&strip_html_tags("Why latency < 1ms matters in Rust")),
            "Why latency < 1ms matters in Rust"
        );
        assert_eq!(
            collapse_whitespace(&strip_html_tags("Complexity O(n) < O(n log n) > O(1)")),
            "Complexity O(n) < O(n log n) > O(1)"
        );
        assert_eq!(
            collapse_whitespace(&strip_html_tags("<p>Hello <strong>world</strong></p> <!-- c -->")),
            "Hello world"
        );

        let dir = TempDir::new().unwrap();
        let config = StokeConfig::load_from_str(
            r#"
sites:
  - handle: default
    name: Perf Blog
    locale: en
    url_prefix: /
    url: https://perf.example.com
    default: true
"#,
        )
        .unwrap();
        write_file(
            dir.path(),
            "content/collections/articles/collection.yaml",
            "title: Articles\nroute: /articles/{slug}\ndated: true\n",
        );
        write_file(
            dir.path(),
            "content/collections/articles/2026-12-01.fast-ssr.md",
            r#"---
id: art-perf
slug: fast-ssr
title: Fast SSR
status: published
published_at: 2026-12-01T09:00:00Z
updated_at: 2026-12-01T09:00:00Z
---
Achieve p99 latency < 1ms and throughput > 50k req/s in pure Rust.
"#,
        );
        write_file(dir.path(), "templates/head.html", "{{ seo_head() }}");

        let graph = Arc::new(ContentGraph::build(dir.path(), config).await.unwrap());
        let engine = TemplateEngine::new(dir.path().join("templates")).unwrap();
        let now = fixed_now();

        let resolved = SiteRouter::resolve_at(&graph, "perf.example.com", "/articles/fast-ssr", false, now);
        let cascade = DataCascade::assemble_lazy_base_with_options(
            &stoke_core::augment::Augmenter::new(&graph),
            &resolved,
            &CascadeRequest::from_uri("perf.example.com", "/articles/fast-ssr"),
            false,
            now,
        );
        // Finding #1: `assemble_lazy_base_with_options` skips eager Layer 6 entry serialization.
        assert!(!cascade.variables().contains_key("entry"));
        let entry_arc = match &resolved {
            crate::router::RouteMatch::Entry { entry, .. } => Arc::clone(entry),
            _ => panic!("expected Entry match"),
        };
        let lazy_ctx = crate::lazy_entry::LazyCascadeContext::from_data_cascade(
            &cascade,
            Some(Arc::new(crate::lazy_entry::LazyEntry::new(
                Arc::clone(&graph),
                entry_arc,
            ))),
        );
        let html = engine
            .render_with_graph(
                "head.html",
                minijinja::Value::from_object(lazy_ctx),
                RenderScope::new(Arc::clone(&graph), "default", "/articles/fast-ssr").with_now(now),
            )
            .unwrap();

        assert!(
            html.contains("latency &lt; 1ms and throughput &gt; 50k req/s"),
            "meta description corrupted literal `<`: {html}"
        );

        let rss = generate_rss_xml(&graph, "articles", None, now).unwrap();
        assert!(
            rss.contains("latency &lt; 1ms and throughput &gt; 50k req/s"),
            "RSS description corrupted literal `<`: {rss}"
        );
    }

    #[tokio::test]
    async fn author_resolution_hides_draft_authors_and_rejects_unsafe_urls() {
        // Finding #5: draft authors must not leak in public JSON-LD, and `javascript:` / `//` author URLs must be rejected.
        let dir = TempDir::new().unwrap();
        let (mut graph_arc, engine) = build_single_site_fixture(&dir).await;
        let now = fixed_now();

        write_file(
            dir.path(),
            "content/collections/authors/ghost.md",
            "---\nid: author-draft\nslug: ghost\ntitle: Secret Draft Author\nstatus: draft\n---\n",
        );
        write_file(
            dir.path(),
            "content/collections/articles/2026-12-04.draft-author-post.md",
            r#"---
id: art-draft-author
slug: draft-author-post
title: Draft Author Post
status: published
published_at: 2026-12-04T09:00:00Z
updated_at: 2026-12-04T09:00:00Z
author: author-draft
---
Body.
"#,
        );
        let config = (*graph_arc.config).clone();
        graph_arc = Arc::new(ContentGraph::build(dir.path(), config).await.unwrap());

        let resolved = SiteRouter::resolve_at(
            &graph_arc,
            "example.com",
            "/articles/draft-author-post",
            false,
            now,
        );
        let cascade = DataCascade::assemble_with_options(
            &stoke_core::augment::Augmenter::new(&graph_arc),
            &resolved,
            &CascadeRequest::from_uri("example.com", "/articles/draft-author-post"),
            false,
            now,
        );
        let public_html = engine
            .render_with_graph(
                "head.html",
                cascade.to_minijinja_value(),
                RenderScope::new(Arc::clone(&graph_arc), "default", "/articles/draft-author-post")
                    .with_now(now),
            )
            .unwrap();
        let ld = extract_json_ld(&public_html);
        let article = ld["@graph"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["@type"] == "BlogPosting")
            .unwrap();
        assert!(
            article.get("author").is_none(),
            "public JSON-LD must not leak draft author or internal ID: {article}"
        );
        assert!(!public_html.contains("Secret Draft Author"));

        // Unsafe `javascript:` and protocol-relative `//evil.com` author URLs must be dropped.
        let unsafe_author_html = engine
            .render_with_graph(
                "head.html",
                minijinja::context! {
                    site => minijinja::context! { name => "Stoke", url => "https://example.com", locale => "en", url_prefix => "/" },
                    collection => minijinja::context! { handle => "articles", title => "Articles", dated => true, route => "/articles/{slug}" },
                    entry => minijinja::context! {
                        id => "art-unsafe-author",
                        slug => "unsafe-author",
                        uri => "/articles/unsafe-author",
                        title => "Unsafe Author URL",
                        status => "published",
                        author => minijinja::context! {
                            name => "Bob",
                            url => "javascript:alert(1)",
                        },
                    },
                    request => minijinja::context! { matched_path => "/articles/unsafe-author" },
                },
                RenderScope::new(Arc::clone(&graph_arc), "default", "/articles/unsafe-author")
                    .with_now(now),
            )
            .unwrap();
        let unsafe_ld = extract_json_ld(&unsafe_author_html);
        let unsafe_article = unsafe_ld["@graph"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["@type"] == "BlogPosting")
            .unwrap();
        assert_eq!(unsafe_article["author"]["name"], "Bob");
        assert!(
            unsafe_article["author"].get("url").is_none(),
            "unsafe author URL must be rejected: {unsafe_article}"
        );
        assert!(!unsafe_author_html.contains("javascript:"));
    }

    #[tokio::test]
    async fn multi_site_host_scoping_prefix_rss_excerpt_truncation_and_inherited_noindex() {
        // Findings #4, #6, #12, #13
        let dir = TempDir::new().unwrap();
        let (graph, engine) = build_multi_site_fixture(&dir).await;
        let now = fixed_now();

        // Finding #6: FR prefix site RSS autodiscovery & atom:link self include `/fr/rss/articles.xml`.
        let fr_match =
            SiteRouter::resolve_at(&graph, "example.com", "/fr/articles/guide-seo-rust", false, now);
        let fr_cascade = DataCascade::assemble_with_options(
            &stoke_core::augment::Augmenter::new(&graph),
            &fr_match,
            &CascadeRequest::from_uri("example.com", "/fr/articles/guide-seo-rust"),
            false,
            now,
        );
        let fr_html = engine
            .render_with_graph(
                "head.html",
                fr_cascade.to_minijinja_value(),
                RenderScope::new(Arc::clone(&graph), "fr", "/articles/guide-seo-rust").with_now(now),
            )
            .unwrap();
        assert!(
            fr_html.contains("href=\"https://example.com/fr/rss/articles.xml\""),
            "FR RSS autodiscovery must include /fr prefix: {fr_html}"
        );
        let fr_rss = generate_rss_xml(&graph, "articles", Some("fr"), now).unwrap();
        assert!(fr_rss.contains(
            "<atom:link href=\"https://example.com/fr/rss/articles.xml\" rel=\"self\" type=\"application/rss+xml\" />"
        ));

        // Finding #6: host-scoped robots.txt & sitemap.xml
        let de_robots = generate_robots_txt_for_host(&graph.config, Some("de.example.com"));
        assert!(de_robots.contains("Sitemap: https://de.example.com/sitemap.xml\n"));
        let en_robots = generate_robots_txt_for_host(&graph.config, Some("example.com"));
        assert!(en_robots.contains("Sitemap: https://example.com/sitemap.xml\n"));

        // Publish DE entry and add a future scheduled entry + non-localizable inherited `seo_noindex` cluster.
        write_file(
            dir.path(),
            "blueprints/collections/articles/article.yaml",
            r#"handle: article
namespace: collections/articles
title: Article
sections:
  main:
    display: Main
    fields:
      - handle: title
        display: Title
        type: text
      - handle: excerpt
        display: Excerpt
        type: textarea
      - handle: seo_noindex
        display: Noindex
        type: toggle
        localizable: false
"#,
        );
        write_file(
            dir.path(),
            "content/collections/articles/de/2026-12-01.rust-seo-de.md",
            r#"---
id: art-de
origin_id: art-en
slug: rust-seo-de
title: Rust SEO Leitfaden
status: published
published_at: 2026-12-01T09:00:00Z
updated_at: 2026-12-08T10:00:00Z
---
Deutscher Leitfaden.
"#,
        );
        write_file(
            dir.path(),
            "content/collections/articles/en/2026-12-15.scheduled.md",
            r#"---
id: art-scheduled
slug: scheduled
title: Scheduled Entry
status: published
published_at: 2026-12-15T09:00:00Z
updated_at: 2026-12-08T10:00:00Z
---
Future.
"#,
        );
        // Cluster where `en` origin sets non-localizable `seo_noindex: true` and `fr` inherits it.
        write_file(
            dir.path(),
            "content/collections/articles/en/2026-12-02.private-origin.md",
            r#"---
id: priv-en
slug: private-origin
title: Private Origin
status: published
published_at: 2026-12-02T09:00:00Z
updated_at: 2026-12-02T09:00:00Z
seo_noindex: true
excerpt: "This is a deliberately long explicit excerpt that exceeds one hundred and sixty characters so we verify consistent word-boundary truncation across both graph_entry and state_entry code paths without drifting behavior."
---
Body.
"#,
        );
        write_file(
            dir.path(),
            "content/collections/articles/fr/2026-12-02.prive-enfant.md",
            r#"---
id: priv-fr
origin_id: priv-en
slug: prive-enfant
title: Prive Enfant
status: published
published_at: 2026-12-02T09:00:00Z
updated_at: 2026-12-02T09:00:00Z
---
Corps.
"#,
        );

        let graph2 = Arc::new(
            ContentGraph::build(dir.path(), (*graph.config).clone())
                .await
                .unwrap(),
        );

        // Finding #4: `next_sitemap_scheduled_publish_at` detects the Dec 15 future post.
        assert_eq!(
            next_sitemap_scheduled_publish_at(&graph2, now),
            Some(Utc.with_ymd_and_hms(2026, 12, 15, 9, 0, 0).unwrap())
        );

        // Finding #6: host-scoped sitemap for `de.example.com` contains only `de.example.com` `<loc>`
        // while keeping cross-host `<xhtml:link>` alternates to `example.com`.
        let de_sitemap = generate_sitemap_xml_for_host(&graph2, Some("de.example.com"), now);
        assert!(de_sitemap.contains("<loc>https://de.example.com/articles/rust-seo-de</loc>"));
        assert!(!de_sitemap.contains("<loc>https://example.com/"));
        assert!(de_sitemap.contains(
            "<xhtml:link rel=\"alternate\" hreflang=\"en-US\" href=\"https://example.com/articles/rust-seo\" />"
        ));

        // Finding #13: `priv-fr` inherits `seo_noindex: true` from `priv-en`, so it is excluded
        // from sitemap and RSS and emits `<meta name="robots" content="noindex, nofollow">`.
        let all_sitemap = generate_sitemap_xml(&graph2, now);
        assert!(!all_sitemap.contains("private-origin"));
        assert!(!all_sitemap.contains("prive-enfant"));
        let fr_rss2 = generate_rss_xml(&graph2, "articles", Some("fr"), now).unwrap();
        assert!(!fr_rss2.contains("Prive Enfant"));

        let priv_fr_match =
            SiteRouter::resolve_at(&graph2, "example.com", "/fr/articles/prive-enfant", false, now);
        let priv_fr_cascade = DataCascade::assemble_with_options(
            &stoke_core::augment::Augmenter::new(&graph2),
            &priv_fr_match,
            &CascadeRequest::from_uri("example.com", "/fr/articles/prive-enfant"),
            false,
            now,
        );
        let priv_fr_html = engine
            .render_with_graph(
                "head.html",
                priv_fr_cascade.to_minijinja_value(),
                RenderScope::new(Arc::clone(&graph2), "fr", "/articles/prive-enfant").with_now(now),
            )
            .unwrap();
        assert!(priv_fr_html.contains("<meta name=\"robots\" content=\"noindex, nofollow\">"));

        // Finding #12: long `excerpt` on `graph_entry` (`priv-en`) is truncated <= 160 chars.
        let priv_en_match =
            SiteRouter::resolve_at(&graph2, "example.com", "/articles/private-origin", false, now);
        let priv_en_cascade = DataCascade::assemble_with_options(
            &stoke_core::augment::Augmenter::new(&graph2),
            &priv_en_match,
            &CascadeRequest::from_uri("example.com", "/articles/private-origin"),
            false,
            now,
        );
        let priv_en_html = engine
            .render_with_graph(
                "head.html",
                priv_en_cascade.to_minijinja_value(),
                RenderScope::new(Arc::clone(&graph2), "en", "/articles/private-origin").with_now(now),
            )
            .unwrap();
        let ld = extract_json_ld(&priv_en_html);
        let webpage = ld["@graph"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["@type"] == "WebPage")
            .unwrap();
        let excerpt_desc = webpage["description"].as_str().unwrap();
        assert!(
            excerpt_desc.chars().count() <= 160 && excerpt_desc.ends_with("..."),
            "expected <= 160-char truncated excerpt, got ({} chars): {excerpt_desc}",
            excerpt_desc.chars().count()
        );
    }

    #[tokio::test]
    async fn json_ld_unifies_multisite_org_and_website_keeps_raw_logo_and_accepts_extra_nodes() {
        let dir = TempDir::new().unwrap();
        let (graph, engine) = build_multi_site_fixture(&dir).await;
        let now = fixed_now();

        write_file(
            dir.path(),
            "content/globals/en/seo.yaml",
            "organization_name: Syllaboom\norganization_logo: brand/logo.png\n",
        );
        write_file(
            dir.path(),
            "templates/head_with_app.html",
            r#"{{ seo_head(json_ld={
                "@context": "https://schema.org",
                "@type": "MobileApplication",
                "@id": "https://example.com/#app",
                "name": "Syllaboom",
                "operatingSystem": "iOS",
                "publisher": { "@id": "https://example.com/#organization" }
            }) }}"#,
        );
        write_file(
            dir.path(),
            "templates/head_with_var.html",
            r#"{% set seo_json_ld = [{ "@type": "SoftwareApplication", "name": "Syllaboom Web" }] %}{{ seo_head() }}"#,
        );
        engine.reload().unwrap();

        let graph = Arc::new(
            ContentGraph::build(dir.path(), (*graph.config).clone())
                .await
                .unwrap(),
        );

        let en_match =
            SiteRouter::resolve_at(&graph, "example.com", "/articles/rust-seo", false, now);
        let en_cascade = DataCascade::assemble_with_options(
            &stoke_core::augment::Augmenter::new(&graph),
            &en_match,
            &CascadeRequest::from_uri("example.com", "/articles/rust-seo"),
            false,
            now,
        );
        let en_html = engine
            .render_with_graph(
                "head_with_app.html",
                en_cascade.to_minijinja_value(),
                RenderScope::new(Arc::clone(&graph), "en", "/articles/rust-seo").with_now(now),
            )
            .unwrap();

        let fr_match =
            SiteRouter::resolve_at(&graph, "example.com", "/fr/articles/guide-seo-rust", false, now);
        let fr_cascade = DataCascade::assemble_with_options(
            &stoke_core::augment::Augmenter::new(&graph),
            &fr_match,
            &CascadeRequest::from_uri("example.com", "/fr/articles/guide-seo-rust"),
            false,
            now,
        );
        let fr_html = engine
            .render_with_graph(
                "head_with_var.html",
                fr_cascade.to_minijinja_value(),
                RenderScope::new(Arc::clone(&graph), "fr", "/articles/guide-seo-rust").with_now(now),
            )
            .unwrap();

        // Exactly ONE JSON-LD script tag per page, even with custom nodes added.
        assert_eq!(en_html.matches("<script type=\"application/ld+json\">").count(), 1);
        assert_eq!(fr_html.matches("<script type=\"application/ld+json\">").count(), 1);

        let en_ld = extract_json_ld(&en_html);
        let fr_ld = extract_json_ld(&fr_html);
        let en_nodes = en_ld["@graph"].as_array().unwrap();
        let fr_nodes = fr_ld["@graph"].as_array().unwrap();

        let en_org = en_nodes.iter().find(|n| n["@type"] == "Organization").unwrap();
        let fr_org = fr_nodes.iter().find(|n| n["@type"] == "Organization").unwrap();
        // Both languages share the single root Organization @id and URL.
        assert_eq!(en_org["@id"], "https://example.com/#organization");
        assert_eq!(fr_org["@id"], "https://example.com/#organization");
        assert_eq!(en_org["url"], "https://example.com/");
        assert_eq!(fr_org["url"], "https://example.com/");
        // Organization logo uses the raw uncropped asset URL (never `/img/og/`), preserving square dims.
        assert_eq!(en_org["logo"]["url"], "https://example.com/assets/brand/logo.png");
        assert_eq!(en_org["logo"]["width"], 512);
        assert_eq!(en_org["logo"]["height"], 512);
        assert!(!en_html.contains("/img/og/brand/logo.png"));

        let en_site = en_nodes.iter().find(|n| n["@type"] == "WebSite").unwrap();
        let fr_site = fr_nodes.iter().find(|n| n["@type"] == "WebSite").unwrap();
        // Both languages on the same origin share one WebSite node listing both locales.
        assert_eq!(en_site["@id"], "https://example.com/#website");
        assert_eq!(fr_site["@id"], "https://example.com/#website");
        assert_eq!(en_site["inLanguage"], json!(["en-US", "fr-FR"]));
        assert_eq!(fr_site["inLanguage"], json!(["en-US", "fr-FR"]));

        // Custom `MobileApplication` node appended to `@graph` with redundant `@context` stripped.
        let app_node = en_nodes
            .iter()
            .find(|n| n["@type"] == "MobileApplication")
            .expect("MobileApplication node missing from @graph");
        assert_eq!(app_node["name"], "Syllaboom");
        assert!(app_node.get("@context").is_none());

        // `seo_json_ld` template variable also appends nodes to `@graph`.
        let web_app_node = fr_nodes
            .iter()
            .find(|n| n["@type"] == "SoftwareApplication")
            .expect("SoftwareApplication node missing from @graph");
        assert_eq!(web_app_node["name"], "Syllaboom Web");
    }

    #[tokio::test]
    async fn site_og_locale_override_applies_to_open_graph_without_altering_hreflang() {
        let dir = TempDir::new().unwrap();
        let config = StokeConfig::load_from_str(
            r#"
sites:
  - handle: el
    name: Syllaboom
    locale: el
    og_locale: el_GR
    url_prefix: /
    url: https://syllaboom.example
    default: true
  - handle: en
    name: Syllaboom
    locale: en
    og_locale: en_US
    url_prefix: /en
    url: https://syllaboom.example
    fallback_site: el
"#,
        )
        .unwrap();

        write_file(
            dir.path(),
            "content/collections/pages/collection.yaml",
            "title: Pages\nroute: /{slug}\ndated: false\nsites:\n  - el\n  - en\n",
        );
        write_file(
            dir.path(),
            "content/collections/pages/el/support.md",
            "---\nid: sup-el\nslug: support\ntitle: Υποστήριξη\nstatus: published\n---\n",
        );
        write_file(
            dir.path(),
            "content/collections/pages/en/support.md",
            "---\nid: sup-en\norigin_id: sup-el\nslug: support\ntitle: Support\nstatus: published\n---\n",
        );
        write_file(dir.path(), "templates/head.html", "{{ seo_head() }}");

        let graph = Arc::new(ContentGraph::build(dir.path(), config).await.unwrap());
        let engine = TemplateEngine::new(dir.path().join("templates")).unwrap();
        let now = fixed_now();

        let el_match = SiteRouter::resolve_at(&graph, "syllaboom.example", "/support", false, now);
        let el_cascade = DataCascade::assemble_with_options(
            &stoke_core::augment::Augmenter::new(&graph),
            &el_match,
            &CascadeRequest::from_uri("syllaboom.example", "/support"),
            false,
            now,
        );
        let el_html = engine
            .render_with_graph(
                "head.html",
                el_cascade.to_minijinja_value(),
                RenderScope::new(Arc::clone(&graph), "el", "/support").with_now(now),
            )
            .unwrap();

        // Open Graph uses configured `og_locale` (`el_GR` / `en_US`)
        assert!(el_html.contains("<meta property=\"og:locale\" content=\"el_GR\">"));
        assert!(el_html.contains("<meta property=\"og:locale:alternate\" content=\"en_US\">"));
        // hreflang keeps the bare BCP 47 `locale` (`el` / `en`)
        assert!(el_html.contains(
            "<link rel=\"alternate\" hreflang=\"el\" href=\"https://syllaboom.example/support\">"
        ));
        assert!(el_html.contains(
            "<link rel=\"alternate\" hreflang=\"en\" href=\"https://syllaboom.example/en/support\">"
        ));
    }

    #[tokio::test]
    async fn localized_asset_alt_resolves_per_site_in_seo_head_and_picture() {
        let dir = TempDir::new().unwrap();
        let config = StokeConfig::load_from_str(
            r#"
sites:
  - handle: el
    name: Syllaboom
    locale: el
    url_prefix: /
    url: https://syllaboom.example
    default: true
  - handle: en
    name: Syllaboom
    locale: en
    url_prefix: /en
    url: https://syllaboom.example
    fallback_site: el
"#,
        )
        .unwrap();

        write_file(
            dir.path(),
            "content/collections/pages/collection.yaml",
            "title: Pages\nroute: /{slug}\ndated: false\nsites:\n  - el\n  - en\n",
        );
        write_file(
            dir.path(),
            "content/collections/pages/el/home.md",
            "---\nid: home-el\nslug: home\ntitle: Αρχική\nfeatured_image: heroes/bilingual.jpg\nstatus: published\n---\n",
        );
        write_file(
            dir.path(),
            "content/collections/pages/en/home.md",
            "---\nid: home-en\norigin_id: home-el\nslug: home\ntitle: Home\nfeatured_image: heroes/bilingual.jpg\nstatus: published\n---\n",
        );
        write_file(
            dir.path(),
            "templates/page.html",
            "{{ seo_head() }}\n{{ picture('heroes/bilingual.jpg', widths=[640]) }}",
        );

        let graph = Arc::new(ContentGraph::build(dir.path(), config).await.unwrap());
        let engine = TemplateEngine::with_config(
            dir.path().join("templates"),
            TemplateEngineConfig::default().with_media_resolver(Arc::new(MockMetaResolver)),
        )
        .unwrap();
        let now = fixed_now();

        let el_match = SiteRouter::resolve_at(&graph, "syllaboom.example", "/home", false, now);
        let el_cascade = DataCascade::assemble_with_options(
            &stoke_core::augment::Augmenter::new(&graph),
            &el_match,
            &CascadeRequest::from_uri("syllaboom.example", "/home"),
            false,
            now,
        );
        let el_html = engine
            .render_with_graph(
                "page.html",
                el_cascade.to_minijinja_value(),
                RenderScope::new(Arc::clone(&graph), "el", "/home").with_now(now),
            )
            .unwrap();
        assert!(el_html.contains("<meta property=\"og:image:alt\" content=\"Εικόνα ήρωα στα ελληνικά\">"));
        assert!(el_html.contains("<meta name=\"twitter:image:alt\" content=\"Εικόνα ήρωα στα ελληνικά\">"));
        assert!(el_html.contains("alt=\"Εικόνα ήρωα στα ελληνικά\""));

        let en_match = SiteRouter::resolve_at(&graph, "syllaboom.example", "/en/home", false, now);
        let en_cascade = DataCascade::assemble_with_options(
            &stoke_core::augment::Augmenter::new(&graph),
            &en_match,
            &CascadeRequest::from_uri("syllaboom.example", "/en/home"),
            false,
            now,
        );
        let en_html = engine
            .render_with_graph(
                "page.html",
                en_cascade.to_minijinja_value(),
                RenderScope::new(Arc::clone(&graph), "en", "/home").with_now(now),
            )
            .unwrap();
        assert!(en_html.contains("<meta property=\"og:image:alt\" content=\"Hero image in English\">"));
        assert!(en_html.contains("<meta name=\"twitter:image:alt\" content=\"Hero image in English\">"));
        assert!(en_html.contains("alt=\"Hero image in English\""));
    }

    #[tokio::test]
    async fn error_404_title_supports_locale_translations_globals_and_seo_title_var() {
        struct BilingualTranslator;
        impl crate::TemplateTranslator for BilingualTranslator {
            fn translate(&self, locale: Option<&str>, key: &str, _args: &[(&str, String)]) -> String {
                match (locale, key) {
                    (Some("el"), "errors.404.title") => "Η σελίδα δεν βρέθηκε".to_owned(),
                    (Some("en"), "errors.404.title") => "Page Not Found".to_owned(),
                    _ => key.to_owned(),
                }
            }
            fn choice(
                &self,
                _locale: Option<&str>,
                _count: &str,
                singular: &str,
                _plural: &str,
                _args: &[(&str, String)],
            ) -> String {
                singular.to_owned()
            }
        }

        let dir = TempDir::new().unwrap();
        write_file(dir.path(), "templates/404.html", "{{ seo_head() }}");
        write_file(
            dir.path(),
            "templates/404_override.html",
            "{% set seo_title = 'Custom Missing — Syllaboom' %}{{ seo_head() }}",
        );

        let engine = TemplateEngine::with_config(
            dir.path().join("templates"),
            TemplateEngineConfig::default().with_translator(Arc::new(BilingualTranslator)),
        )
        .unwrap();

        // 1. Locale translator resolves localized 404 titles automatically.
        let el_html = engine
            .render_template(
                "404.html",
                minijinja::context! {
                    site => minijinja::context! { handle => "el", name => "Syllaboom", locale => "el", url => "https://syllaboom.example", url_prefix => "/" },
                    http_status => 404,
                },
            )
            .unwrap();
        assert!(el_html.contains("<title>Η σελίδα δεν βρέθηκε — Syllaboom</title>"));

        let en_html = engine
            .render_template(
                "404.html",
                minijinja::context! {
                    site => minijinja::context! { handle => "en", name => "Syllaboom", locale => "en", url => "https://syllaboom.example", url_prefix => "/en" },
                    http_status => 404,
                },
            )
            .unwrap();
        assert!(en_html.contains("<title>Page Not Found — Syllaboom</title>"));

        // 2. `globals.seo.not_found_title` takes precedence over translator fallback.
        let global_html = engine
            .render_template(
                "404.html",
                minijinja::context! {
                    site => minijinja::context! { handle => "el", name => "Syllaboom", locale => "el", url => "https://syllaboom.example", url_prefix => "/" },
                    globals => minijinja::context! { seo => minijinja::context! { not_found_title => "Δεν υπάρχει αυτή η σελίδα" } },
                    http_status => 404,
                },
            )
            .unwrap();
        assert!(global_html.contains("<title>Δεν υπάρχει αυτή η σελίδα — Syllaboom</title>"));

        // 3. `{% set seo_title = ... %}` overrides `<title>` directly from a child template.
        let var_html = engine
            .render_template(
                "404_override.html",
                minijinja::context! {
                    site => minijinja::context! { handle => "en", name => "Syllaboom", locale => "en", url => "https://syllaboom.example", url_prefix => "/en" },
                    http_status => 404,
                },
            )
            .unwrap();
        assert!(var_html.contains("<title>Custom Missing — Syllaboom</title>"));
    }

    #[tokio::test]
    async fn structured_ancestor_seo_title_does_not_hijack_child_page_title() {
        let dir = TempDir::new().unwrap();
        write_file(
            dir.path(),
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
      - handle: seo_title
        display: SEO Title
        type: text
"#,
        );
        write_file(
            dir.path(),
            "content/collections/pages/collection.yaml",
            "title: Pages\nroute: /{parent_uri}/{slug}\nstructured: true\ndefault_blueprint: collections/pages/page\ntemplate: page.html\n",
        );
        write_file(
            dir.path(),
            "content/collections/pages/docs.md",
            "---\nid: docs_root\nslug: docs\nstatus: published\ntitle: Docs\nseo_title: Docs Hub — Acme\n---\n",
        );
        write_file(
            dir.path(),
            "content/collections/pages/getting-started.md",
            "---\nid: docs_child\nslug: getting-started\nstatus: published\ntitle: Getting Started\n---\n",
        );
        write_file(
            dir.path(),
            "content/trees/collections/pages.yaml",
            "tree:\n  - entry: docs_root\n    children:\n      - entry: docs_child\n",
        );
        write_file(dir.path(), "templates/page.html", "{{ seo_head() }}");

        let config = StokeConfig {
            sites: vec![SiteConfig {
                handle: "default".to_owned(),
                name: "Acme".to_owned(),
                locale: "en".to_owned(),
                og_locale: None,
                url_prefix: "/".to_owned(),
                url: "https://acme.example".to_owned(),
                default: true,
                fallback_site: None,
            }],
            ..StokeConfig::default()
        };
        let graph = Arc::new(ContentGraph::build(dir.path(), config).await.unwrap());
        let engine = TemplateEngine::with_config(
            dir.path().join("templates"),
            TemplateEngineConfig::default(),
        )
        .unwrap();
        let now = fixed_now();

        let child_match =
            SiteRouter::resolve_at(&graph, "acme.example", "/docs/getting-started", false, now);
        let cascade = DataCascade::assemble_with_options(
            &stoke_core::augment::Augmenter::new(&graph),
            &child_match,
            &CascadeRequest::from_uri("acme.example", "/docs/getting-started"),
            false,
            now,
        );
        let html = engine
            .render_with_graph(
                "page.html",
                cascade.to_minijinja_value(),
                RenderScope::new(Arc::clone(&graph), "default", "/docs/getting-started")
                    .with_now(now),
            )
            .unwrap();

        assert!(
            html.contains("<title>Getting Started — Acme</title>"),
            "parent seo_title must not hijack child page title; got: {html}"
        );
        assert!(!html.contains("Docs Hub — Acme"), "got: {html}");
    }

    #[test]
    fn seo_head_extra_json_ld_escapes_script_breakout_and_flattens_nested_graph() {
        let dir = TempDir::new().unwrap();
        write_file(
            dir.path(),
            "templates/page.html",
            "{{ seo_head(json_ld={'@context': 'https://schema.org', '@graph': [{'@type': 'Product', 'name': '</script><img src=x onerror=alert(1)>'}]}) }}",
        );
        let engine = TemplateEngine::with_config(
            dir.path().join("templates"),
            TemplateEngineConfig::default(),
        )
        .unwrap();
        let html = engine
            .render_template(
                "page.html",
                minijinja::context! {
                    site => minijinja::context! { handle => "en", name => "Acme", locale => "en", url => "https://acme.example", url_prefix => "/" },
                },
            )
            .unwrap();

        assert!(
            !html.contains("</script><img"),
            "raw </script> breakout must never appear inside JSON-LD: {html}"
        );
        assert!(html.contains("\\u003c/script\\u003e"), "got: {html}");
        let start = html.find("<script type=\"application/ld+json\">").unwrap()
            + "<script type=\"application/ld+json\">".len();
        let end = html[start..].find("</script>").unwrap() + start;
        let parsed: serde_json::Value = serde_json::from_str(&html[start..end]).unwrap();
        let graph = parsed["@graph"].as_array().unwrap();
        assert!(
            graph.iter().any(|n| n.get("@type").and_then(|t| t.as_str()) == Some("Product")),
            "nested @graph should be flattened into outer @graph: {parsed}"
        );
        assert!(
            !graph.iter().any(|n| n.get("@graph").is_some()),
            "must not emit nested @graph inside @graph: {parsed}"
        );
    }
