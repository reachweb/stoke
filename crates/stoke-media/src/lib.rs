//! Pure-Rust media disk abstraction, sidecar `.meta/*.yaml` metadata, and upload security.

mod backlinks;
pub mod disk;
pub mod metadata;
mod sniff;
mod svg;

pub use disk::{
    AssetItem, BoxFuture, LocalMediaDisk, MediaDisk, MediaError, MediaService, StoredObjectMeta,
    SvgUploadPolicy, find_asset_backlinks, mime_matches_allowlist, sanitize_svg_bytes,
    sniff_mime_type,
};
pub use metadata::{
    AssetMeta, AssetMetaUpdate, DEFAULT_FOCAL_POINT, MAX_SIDECAR_BYTES, SIDECAR_DIR_NAME,
    is_sidecar_path, parse_sidecar_yaml, serialize_sidecar_yaml, sidecar_parse_options,
    sidecar_path_for, sidecar_serializer_options, validate_focal_point,
};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_is_populated() {
        assert!(!VERSION.is_empty());
    }
}
