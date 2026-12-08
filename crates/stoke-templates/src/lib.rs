//! CMS-owned MiniJinja template engine, Data Cascade, URI router, filters, SEO helpers, and
//! template linting.
//!
//! Pure Rust crate with zero dependency on `laravel-rust`.

pub mod cascade;
pub mod router;

pub use cascade::{CascadeRequest, DataCascade, ResolvedNavNode, augmented_value_to_json};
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
