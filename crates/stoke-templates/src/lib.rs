//! CMS-owned MiniJinja template engine, Data Cascade, URI router, filters, SEO helpers, and
//! template linting.
//!
//! Pure Rust crate with zero dependency on `laravel-rust`.

pub mod cascade;
pub mod engine;
pub mod filters;
pub mod functions;
pub mod lazy_entry;
pub mod router;

pub use cascade::{CascadeRequest, DataCascade, ResolvedNavNode, augmented_value_to_json};
pub use engine::{
    ALLOWED_TEMPLATE_EXTENSIONS, DEFAULT_RECURSION_LIMIT, DEFAULT_WATCHER_DEBOUNCE, RenderScope,
    TemplateEngine, TemplateEngineConfig, TemplateError, TemplateWatcher,
};
pub use filters::{
    DefaultMediaUrlResolver, ImageTransformRequest, MediaUrlResolver, ResolvedImageMeta,
};
pub use functions::{MAX_BLOCK_RENDER_DEPTH, is_valid_block_handle};
pub use lazy_entry::{LazyCascadeContext, LazyEntry, LazyEntrySummary, LazyRawEntry};
pub use router::{
    CustomRoute, RouteMatch, SiteRouter, entry_template_candidates,
    entry_template_candidates_in_graph, select_template,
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
