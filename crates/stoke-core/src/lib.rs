//! Core flat-file CMS engine, schema definitions, safe filesystem primitives, and configuration.

pub mod augment;
pub mod codec;
pub mod config;
pub mod fs;
pub mod loader;
pub mod lockfile;
pub mod media;
pub mod models;
pub mod net;
pub mod parallel;
pub mod query;
pub mod scaffold;
pub mod schema;
pub mod search;
pub mod store;
pub mod validation;

/// Crate version identifier for smoke diagnostics.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_is_populated() {
        assert!(!VERSION.is_empty());
    }
}
