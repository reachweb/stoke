//! Pure-Rust media disk abstraction, sidecar `.meta/*.yaml` metadata, upload security,
//! HMAC URL signing, and on-the-fly responsive image transformation pipeline.

mod backlinks;
pub mod disk;
pub mod metadata;
pub mod signer;
mod sniff;
mod svg;
pub mod transform;

pub use disk::{
    AssetItem, BoxFuture, LocalMediaDisk, MediaDisk, MediaError, MediaService, StoredObjectMeta,
    SvgUploadPolicy, SyncMetadataOptions, SyncMetadataReport, SyncSkippedAsset,
    find_all_asset_backlinks, find_asset_backlinks, inspect_svg_dimensions,
    mime_matches_allowlist, sanitize_svg_bytes, sniff_mime_type,
};
pub use stoke_core::media::LocalizedText;
pub use metadata::{
    AssetMeta, AssetMetaUpdate, DEFAULT_FOCAL_POINT, MAX_SIDECAR_BYTES, PRIVATE_RESERVED_DIR_NAME,
    SIDECAR_DIR_NAME, asset_meta_etag, is_reserved_private_path, is_sidecar_path,
    normalize_asset_rel_path, parse_sidecar_yaml, serialize_sidecar_yaml, sidecar_parse_options,
    sidecar_path_for, sidecar_serializer_options, validate_focal_point,
};
pub use signer::{
    DEFAULT_TRANSFORM_QUALITY, OutputFormat, TransformParams, preset_url, sign_transform,
    signed_custom_url, verify_transform,
};
pub use transform::{
    CROP_ENCODE_QUALITY, ComputedGeometry, CropRequest, CroppedImage, DEFAULT_MAX_DECODE_PIXELS,
    HARD_MAX_DECODE_PIXELS, ImageTransformer, MAX_AVIF_PIXELS, MAX_DECODER_ALLOC_BYTES,
    OG_MAX_BYTES, OrientedRasterDimensions, ResizedPixels, SEMAPHORE_ACQUIRE_TIMEOUT,
    TransformError, TransformOutcome, TransformedImage, compute_geometry, decode_raster_safe,
    encode_pixels, inspect_oriented_raster_dimensions, project_focal_point_to_crop,
    resize_color_correct,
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
