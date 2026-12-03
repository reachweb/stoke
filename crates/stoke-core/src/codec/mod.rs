//! Deterministic YAML 1.2 frontmatter codec.

pub mod frontmatter;

pub use frontmatter::{
    CodecError, FrontmatterDocument, MAX_FRONTMATTER_BYTES, SYSTEM_KEYS,
    frontmatter_parse_options, frontmatter_serializer_options, parse_frontmatter,
    serialize_frontmatter,
};
