//! CMS-owned MiniJinja template engine, Data Cascade, URI router, filters, SEO helpers, and
//! template linting.
//!
//! Pure Rust crate with zero dependency on `laravel-rust`.

pub mod cascade;
pub mod engine;
pub mod filters;
pub mod forms;
pub mod functions;
pub mod lazy_entry;
pub mod links;
pub mod lint;
pub mod router;
pub mod seo;
pub mod static_export;
pub mod vite;

pub use cascade::{CascadeRequest, DataCascade, ResolvedNavNode, augmented_value_to_json};
pub use engine::{
    ALLOWED_TEMPLATE_EXTENSIONS, DEFAULT_RECURSION_LIMIT, DEFAULT_TEMPLATE_FUEL,
    DEFAULT_WATCHER_DEBOUNCE, MAX_RECORDED_PREVIEW_ENTRIES, PreviewEntryCollector, RenderScope,
    TemplateEngine, TemplateEngineConfig, TemplateError, TemplateWatcher, validate_template_name,
};
pub use filters::{
    DefaultMediaUrlResolver, ImageTransformRequest, MediaUrlResolver, ResolvedImageMeta,
};
pub use forms::{
    AutomagicRenderParams, DefaultFormTokenSigner, FormFlashState, FormTokenSigner,
    STOKE_FORMS_JS_URL, render_automagic_page_html,
};
pub use functions::{
    DefaultTemplateTranslator, MAX_BLOCK_RENDER_DEPTH, TemplateTranslator, is_valid_block_handle,
    is_valid_stoke_block_id, is_valid_stoke_entry_id, is_valid_stoke_field_path,
    replace_translation_placeholders,
};
pub use lazy_entry::{LazyCascadeContext, LazyEntry, LazyEntrySummary, LazyRawEntry};
pub use links::{
    BrokenImage, BrokenLink, LinkCheckOptions, LinkCheckReport, LinkChecker, MissingAltImage,
};
pub use lint::{AssetChecker, FilesystemAssetChecker, ProjectValidator, ValidationReport};
pub use router::{
    CustomRoute, RouteMatch, SiteRouter, entry_template_candidates,
    entry_template_candidates_in_graph, normalize_host, select_template,
};
pub use seo::{
    escape_html_attr, escape_xml, format_og_locale, generate_robots_txt,
    generate_robots_txt_for_host, generate_rss_xml, generate_sitemap_xml,
    generate_sitemap_xml_for_host, next_sitemap_scheduled_publish_at, normalize_bcp47_locale,
    serialize_json_ld_safe,
};
pub use static_export::{
    RenderedStaticImage, StaticBrokenLink, StaticExportError, StaticExportOptions,
    StaticExportReport, StaticExporter, StaticHtmlStyle, StaticImageRenderer, StaticImageRequest,
    parse_srcset_urls, uri_to_static_html_path, uri_to_static_html_path_with_style,
    validate_and_prepare_out_dir,
};
pub use vite::{
    DEFAULT_SITE_BUILD_DIR, SiteViteResolver, VITE_MANIFEST_MISSING_PREFIX,
    is_vite_manifest_missing_error, public_static_file_exists, read_validated_hot_origin,
    resolve_public_asset_url, sanitize_asset_base_url,
};

/// Crate version identifier for diagnostics.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_is_populated() {
        assert!(!VERSION.is_empty());
    }
}
