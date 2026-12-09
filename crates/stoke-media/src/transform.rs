//! Pure-Rust on-the-fly responsive image transformation pipeline.
//!
//! Implements the locked `R2.2` design:
//! - 4-layer decompression-bomb protection (byte cap + magic sniff, header-only `imagesize`
//!   preflight, `image::Limits` 128 MiB allocation ceiling, frame-1 decode + EXIF orientation
//!   applied & stripped).
//! - Color-correct linear `u16` premultiplied-alpha SIMD resizing via `fast_image_resize` v6.2
//!   with process-global `OnceLock<PixelComponentMapper>`, opaque `U8x3`/`U16x3` fast-path,
//!   in-place `MulDiv` (zero extra full-resolution alpha buffer), and no-op short-circuit.
//! - Pure-Rust encoders: `image-webp` (`WebPEncoder` + `EncoderParams`), `ravif` (`BitDepth::Eight`,
//!   clamped quality `40..=85`, speed `7`/`8`, bounded threads, `1920x1080` max area), `image`
//!   JPEG (flattened onto `#FFFFFF` with optional `580 KiB` OG quality step-down), and `image`
//!   PNG (`CompressionType::Fast`, `FilterType::Adaptive`).
//! - Content-addressed BLAKE3 disk cache written atomically via `SafePath` + `atomic_write_bytes`,
//!   two-tier Tokio semaphore isolation (`general` + `avif`) with 10s timeout, and in-memory
//!   singleflight coalescing for concurrent identical cache misses.

use std::collections::HashMap;
use std::fs;
use std::io::{self, Cursor};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::Duration;

use fast_image_resize::images::Image as FirImage;
use fast_image_resize::{
    CropBox, FilterType, MulDiv, PixelComponentMapper, PixelType, ResizeAlg, ResizeOptions,
    Resizer, create_srgb_mapper,
};
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType as PngCompression, FilterType as PngFilter, PngEncoder};
use image::metadata::Orientation;
use image::{DynamicImage, ExtendedColorType, ImageDecoder, ImageEncoder, ImageError, ImageFormat, ImageReader, Limits};
use stoke_core::config::{MediaConfig, MediaFit};
use stoke_core::fs::{SafePath, atomic_write_bytes};
use thiserror::Error;
use tokio::sync::{Semaphore, watch};
use tracing::warn;

use crate::disk::{MediaError, MediaService};
use crate::metadata::{DEFAULT_FOCAL_POINT, normalize_asset_rel_path};
use crate::signer::{OutputFormat, TransformParams};
use crate::sniff::sniff_mime_type;

/// Default maximum source pixel area (`4096 × 4096 = 16.7 MP`) permitted before full decode.
pub const DEFAULT_MAX_DECODE_PIXELS: u64 = 16_777_216;

/// Hard upper ceiling (`25 MP`) on source pixel area regardless of config overrides.
pub const HARD_MAX_DECODE_PIXELS: u64 = 25_000_000;

/// Decoder memory allocation ceiling (`128 MiB`) enforced via `image::Limits`.
pub const MAX_DECODER_ALLOC_BYTES: u64 = 128 * 1024 * 1024;

/// Maximum permitted output pixel area for on-the-fly AVIF encodes (`1920 × 1080`).
pub const MAX_AVIF_PIXELS: u64 = 2_073_600;

/// Maximum JPEG byte target (`580 KiB`) for `og` social preview images (WhatsApp 600 KB cap).
pub const OG_MAX_BYTES: usize = 580 * 1024;

/// Default semaphore wait timeout before returning [`TransformError::Busy`] (`503`).
pub const SEMAPHORE_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(10);

/// Cached sRGB <-> linear LUTs (~384 KiB built once per process).
static SRGB_MAPPER: OnceLock<PixelComponentMapper> = OnceLock::new();

fn srgb_mapper() -> &'static PixelComponentMapper {
    SRGB_MAPPER.get_or_init(create_srgb_mapper)
}

/// Errors returned by parameter validation, decoding, resizing, encoding, and caching.
#[derive(Debug, Error)]
pub enum TransformError {
    /// Invalid query/preset transform parameters.
    #[error("invalid transform parameters: {0}")]
    InvalidParams(String),

    /// Unsafe or malformed relative asset path.
    #[error("invalid asset path: {0}")]
    InvalidPath(String),

    /// Named preset does not exist in [`MediaConfig::presets`].
    #[error("unknown media preset `{0}`")]
    UnknownPreset(String),

    /// Requested source asset does not exist on the backing disk.
    #[error("asset not found: `{0}`")]
    AssetNotFound(String),

    /// Output dimensions exceed the on-the-fly AVIF area ceiling (`1920 × 1080`).
    #[error(
        "AVIF output dimensions {width}x{height} exceed maximum allowed area ({max_pixels} pixels)"
    )]
    AvifDimensionsExceeded {
        /// Computed target width.
        width: u32,
        /// Computed target height.
        height: u32,
        /// Maximum allowed AVIF pixel area.
        max_pixels: u64,
    },

    /// Source payload or header dimensions exceeded decompression-bomb safety ceilings.
    #[error("image rejected by decompression-bomb guard: {0}")]
    DecompressionBomb(String),

    /// Source asset is not a rasterizable format supported by the pure-Rust decoder (e.g. AVIF, SVG, PDF).
    #[error("unsupported source codec for raster transform: {0}")]
    UnsupportedSourceCodec(String),

    /// Corrupt or unreadable raster image payload.
    #[error("failed to decode source image: {0}")]
    DecodeFailed(String),

    /// Output encoder failed while producing the transformed derivative.
    #[error("failed to encode transformed image: {0}")]
    EncodeFailed(String),

    /// Transform worker semaphores were saturated beyond the acquire timeout.
    #[error("image transform pipeline is busy; retry shortly")]
    Busy,

    /// Underlying media storage or cache persistence error.
    #[error("media transform storage error: {0}")]
    Storage(String),

    /// Underlying filesystem I/O error.
    #[error("media transform I/O error: {0}")]
    Io(#[from] io::Error),
}

impl From<MediaError> for TransformError {
    fn from(err: MediaError) -> Self {
        match err {
            MediaError::InvalidPath(msg) => Self::InvalidPath(msg),
            MediaError::AssetNotFound(path) => Self::AssetNotFound(path),
            MediaError::FileTooLarge { size, max_bytes } => Self::DecompressionBomb(format!(
                "source asset size ({size} bytes) exceeds maximum allowed ({max_bytes} bytes)"
            )),
            MediaError::Io(io_err) => Self::Io(io_err),
            other => Self::Storage(other.to_string()),
        }
    }
}

/// Cloneable error summary stored inside singleflight `watch` channels.
#[derive(Debug, Clone)]
enum SharedTransformError {
    InvalidParams(String),
    InvalidPath(String),
    UnknownPreset(String),
    AssetNotFound(String),
    AvifDimensionsExceeded {
        width: u32,
        height: u32,
        max_pixels: u64,
    },
    DecompressionBomb(String),
    UnsupportedSourceCodec(String),
    DecodeFailed(String),
    EncodeFailed(String),
    Busy,
    Storage(String),
}

impl SharedTransformError {
    fn from_error(err: &TransformError) -> Self {
        match err {
            TransformError::InvalidParams(m) => Self::InvalidParams(m.clone()),
            TransformError::InvalidPath(m) => Self::InvalidPath(m.clone()),
            TransformError::UnknownPreset(m) => Self::UnknownPreset(m.clone()),
            TransformError::AssetNotFound(m) => Self::AssetNotFound(m.clone()),
            TransformError::AvifDimensionsExceeded {
                width,
                height,
                max_pixels,
            } => Self::AvifDimensionsExceeded {
                width: *width,
                height: *height,
                max_pixels: *max_pixels,
            },
            TransformError::DecompressionBomb(m) => Self::DecompressionBomb(m.clone()),
            TransformError::UnsupportedSourceCodec(m) => Self::UnsupportedSourceCodec(m.clone()),
            TransformError::DecodeFailed(m) => Self::DecodeFailed(m.clone()),
            TransformError::EncodeFailed(m) => Self::EncodeFailed(m.clone()),
            TransformError::Busy => Self::Busy,
            TransformError::Storage(m) => Self::Storage(m.clone()),
            TransformError::Io(io_err) => Self::Storage(io_err.to_string()),
        }
    }

    fn into_error(self) -> TransformError {
        match self {
            Self::InvalidParams(m) => TransformError::InvalidParams(m),
            Self::InvalidPath(m) => TransformError::InvalidPath(m),
            Self::UnknownPreset(m) => TransformError::UnknownPreset(m),
            Self::AssetNotFound(m) => TransformError::AssetNotFound(m),
            Self::AvifDimensionsExceeded {
                width,
                height,
                max_pixels,
            } => TransformError::AvifDimensionsExceeded {
                width,
                height,
                max_pixels,
            },
            Self::DecompressionBomb(m) => TransformError::DecompressionBomb(m),
            Self::UnsupportedSourceCodec(m) => TransformError::UnsupportedSourceCodec(m),
            Self::DecodeFailed(m) => TransformError::DecodeFailed(m),
            Self::EncodeFailed(m) => TransformError::EncodeFailed(m),
            Self::Busy => TransformError::Busy,
            Self::Storage(m) => TransformError::Storage(m),
        }
    }
}

/// Output pixel geometry and focal-point source crop box computed by [`compute_geometry`].
#[derive(Debug, Clone, Copy)]
pub struct ComputedGeometry {
    /// Target output width in pixels (`>= 1`).
    pub dst_width: u32,
    /// Target output height in pixels (`>= 1`).
    pub dst_height: u32,
    /// Source crop rectangle passed to `fast_image_resize`.
    pub crop_box: CropBox,
    /// Whether the target dimensions enlarge the cropped source region.
    pub is_upscale: bool,
}

/// Computes target dimensions and focal-point-centered source [`CropBox`] for all [`MediaFit`] modes.
#[must_use]
pub fn compute_geometry(
    src_w: u32,
    src_h: u32,
    target_w: Option<u32>,
    target_h: Option<u32>,
    fit: MediaFit,
    focal: [f32; 2],
) -> ComputedGeometry {
    let sw = f64::from(src_w.max(1));
    let sh = f64::from(src_h.max(1));
    let fx = f64::from(focal[0].clamp(0.0, 1.0));
    let fy = f64::from(focal[1].clamp(0.0, 1.0));

    let full_box = CropBox {
        left: 0.0,
        top: 0.0,
        width: sw,
        height: sh,
    };

    let (dst_w, dst_h, crop_box) = match fit {
        MediaFit::Cover => {
            let (dw, dh) = match (target_w, target_h) {
                (Some(w), Some(h)) => (w.max(1), h.max(1)),
                (Some(w), None) => (
                    w.max(1),
                    ((f64::from(w.max(1)) * sh) / sw).round().max(1.0) as u32,
                ),
                (None, Some(h)) => (
                    ((f64::from(h.max(1)) * sw) / sh).round().max(1.0) as u32,
                    h.max(1),
                ),
                (None, None) => (src_w.max(1), src_h.max(1)),
            };
            let src_ratio = sw / sh;
            let dst_ratio = f64::from(dw) / f64::from(dh);
            let (cw, ch) = if (src_ratio - dst_ratio).abs() < 1e-6 {
                (sw, sh)
            } else if src_ratio > dst_ratio {
                ((sh * dst_ratio).min(sw), sh)
            } else {
                (sw, (sw / dst_ratio).min(sh))
            };
            let left = (fx * sw - cw / 2.0).clamp(0.0, (sw - cw).max(0.0));
            let top = (fy * sh - ch / 2.0).clamp(0.0, (sh - ch).max(0.0));
            (
                dw,
                dh,
                CropBox {
                    left,
                    top,
                    width: cw,
                    height: ch,
                },
            )
        }
        MediaFit::Crop => {
            let dw = target_w.unwrap_or(src_w).clamp(1, src_w.max(1));
            let dh = target_h.unwrap_or(src_h).clamp(1, src_h.max(1));
            let cw = f64::from(dw);
            let ch = f64::from(dh);
            let left = (fx * sw - cw / 2.0).clamp(0.0, (sw - cw).max(0.0));
            let top = (fy * sh - ch / 2.0).clamp(0.0, (sh - ch).max(0.0));
            (
                dw,
                dh,
                CropBox {
                    left,
                    top,
                    width: cw,
                    height: ch,
                },
            )
        }
        MediaFit::Contain | MediaFit::Inside => {
            let scale_x = target_w.map_or(f64::INFINITY, |w| f64::from(w.max(1)) / sw);
            let scale_y = target_h.map_or(f64::INFINITY, |h| f64::from(h.max(1)) / sh);
            let mut scale = scale_x.min(scale_y);
            if !scale.is_finite() {
                scale = 1.0;
            }
            if matches!(fit, MediaFit::Inside) {
                scale = scale.min(1.0);
            }
            let dw = (sw * scale).round().max(1.0) as u32;
            let dh = (sh * scale).round().max(1.0) as u32;
            (dw, dh, full_box)
        }
    };

    let is_upscale = f64::from(dst_w) > crop_box.width || f64::from(dst_h) > crop_box.height;
    ComputedGeometry {
        dst_width: dst_w,
        dst_height: dst_h,
        crop_box,
        is_upscale,
    }
}

/// Resized 8-bit sRGB pixel buffer ready for encoding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResizedPixels {
    /// Fully opaque 3-channel sRGB8 buffer (`width * height * 3` bytes).
    Rgb8 {
        /// Image width in pixels.
        width: u32,
        /// Image height in pixels.
        height: u32,
        /// Packed RGB8 bytes.
        data: Vec<u8>,
    },
    /// Straight-alpha 4-channel sRGBA8 buffer (`width * height * 4` bytes).
    Rgba8 {
        /// Image width in pixels.
        width: u32,
        /// Image height in pixels.
        height: u32,
        /// Packed RGBA8 bytes.
        data: Vec<u8>,
    },
}

impl ResizedPixels {
    /// Returns `(width, height)` in pixels.
    #[must_use]
    pub const fn dimensions(&self) -> (u32, u32) {
        match self {
            Self::Rgb8 { width, height, .. } | Self::Rgba8 { width, height, .. } => {
                (*width, *height)
            }
        }
    }
}

/// Performs color-correct linear-light `u16` premultiplied-alpha SIMD resizing via
/// `fast_image_resize` v6.2.
///
/// - Short-circuits immediately with zero LUT round-trip when output matches source dimensions
///   and crop covers the full frame.
/// - Detects fully opaque images (including RGBA inputs with all `alpha == 255`) and routes them
///   through the `U8x3 -> U16x3 -> U8x3` fast-path with zero `MulDiv`.
/// - Premultiplies alpha in-place on `linear_src` (`use_alpha(false)` on `Resizer`) to avoid
///   allocating a second full-resolution `U16x4` alpha buffer.
/// - Uses `Lanczos3` on downscale and `CatmullRom` on upscale.
pub fn resize_color_correct(
    img: DynamicImage,
    geom: ComputedGeometry,
) -> Result<ResizedPixels, TransformError> {
    let (src_w, src_h) = (img.width(), img.height());
    let is_noop = geom.dst_width == src_w
        && geom.dst_height == src_h
        && geom.crop_box.left.abs() < 1e-6
        && geom.crop_box.top.abs() < 1e-6
        && (geom.crop_box.width - f64::from(src_w)).abs() < 1e-6
        && (geom.crop_box.height - f64::from(src_h)).abs() < 1e-6;

    // Opaque fast-path detection without unnecessary extra full-buffer copies.
    let rgba_raw_if_transparent: Result<Vec<u8>, Vec<u8>> = match img {
        DynamicImage::ImageRgb8(rgb) => Err(rgb.into_raw()),
        DynamicImage::ImageLuma8(_)
        | DynamicImage::ImageRgb16(_)
        | DynamicImage::ImageLuma16(_)
        | DynamicImage::ImageRgb32F(_) => Err(img.into_rgb8().into_raw()),
        DynamicImage::ImageRgba8(rgba) => {
            if rgba.as_raw().as_chunks::<4>().0.iter().any(|px| px[3] != 255) {
                Ok(rgba.into_raw())
            } else {
                Err(strip_alpha_to_rgb8(&rgba))
            }
        }
        other => {
            let rgba = other.into_rgba8();
            if rgba.as_raw().as_chunks::<4>().0.iter().any(|px| px[3] != 255) {
                Ok(rgba.into_raw())
            } else {
                Err(strip_alpha_to_rgb8(&rgba))
            }
        }
    };

    match rgba_raw_if_transparent {
        Ok(rgba_raw) => {
            if is_noop {
                return Ok(ResizedPixels::Rgba8 {
                    width: src_w,
                    height: src_h,
                    data: rgba_raw,
                });
            }

            let mapper = srgb_mapper();
            let alg = resize_algorithm(geom.is_upscale);
            let options = ResizeOptions::new()
                .resize_alg(alg)
                .crop(
                    geom.crop_box.left,
                    geom.crop_box.top,
                    geom.crop_box.width,
                    geom.crop_box.height,
                )
                .use_alpha(false);

            let src_srgb = FirImage::from_vec_u8(src_w, src_h, rgba_raw, PixelType::U8x4)
                .map_err(|err| TransformError::EncodeFailed(format!("resize buffer error: {err}")))?;
            let mut linear_src = FirImage::new(src_w, src_h, PixelType::U16x4);
            mapper
                .forward_map(&src_srgb, &mut linear_src)
                .map_err(|err| TransformError::EncodeFailed(format!("sRGB forward map error: {err}")))?;
            drop(src_srgb);

            let mul_div = MulDiv::new();
            mul_div
                .multiply_alpha_inplace(&mut linear_src)
                .map_err(|err| TransformError::EncodeFailed(format!("alpha premultiply error: {err}")))?;

            let mut resizer = Resizer::new();
            let mut linear_dst = FirImage::new(geom.dst_width, geom.dst_height, PixelType::U16x4);
            resizer
                .resize(&linear_src, &mut linear_dst, &options)
                .map_err(|err| TransformError::EncodeFailed(format!("SIMD resize error: {err}")))?;
            drop(linear_src);

            mul_div
                .divide_alpha_inplace(&mut linear_dst)
                .map_err(|err| TransformError::EncodeFailed(format!("alpha unpremultiply error: {err}")))?;

            let mut dst_srgb = FirImage::new(geom.dst_width, geom.dst_height, PixelType::U8x4);
            mapper
                .backward_map(&linear_dst, &mut dst_srgb)
                .map_err(|err| TransformError::EncodeFailed(format!("sRGB backward map error: {err}")))?;

            Ok(ResizedPixels::Rgba8 {
                width: geom.dst_width,
                height: geom.dst_height,
                data: dst_srgb.into_vec(),
            })
        }
        Err(rgb_raw) => resize_rgb8_or_noop(rgb_raw, src_w, src_h, geom, is_noop),
    }
}

fn resize_rgb8_or_noop(
    rgb_data: Vec<u8>,
    src_w: u32,
    src_h: u32,
    geom: ComputedGeometry,
    is_noop: bool,
) -> Result<ResizedPixels, TransformError> {
    if is_noop {
        return Ok(ResizedPixels::Rgb8 {
            width: src_w,
            height: src_h,
            data: rgb_data,
        });
    }

    let mapper = srgb_mapper();
    let alg = resize_algorithm(geom.is_upscale);
    let options = ResizeOptions::new()
        .resize_alg(alg)
        .crop(
            geom.crop_box.left,
            geom.crop_box.top,
            geom.crop_box.width,
            geom.crop_box.height,
        )
        .use_alpha(false);

    let src_srgb = FirImage::from_vec_u8(src_w, src_h, rgb_data, PixelType::U8x3)
        .map_err(|err| TransformError::EncodeFailed(format!("resize buffer error: {err}")))?;
    let mut linear_src = FirImage::new(src_w, src_h, PixelType::U16x3);
    mapper
        .forward_map(&src_srgb, &mut linear_src)
        .map_err(|err| TransformError::EncodeFailed(format!("sRGB forward map error: {err}")))?;
    drop(src_srgb);

    let mut resizer = Resizer::new();
    let mut linear_dst = FirImage::new(geom.dst_width, geom.dst_height, PixelType::U16x3);
    resizer
        .resize(&linear_src, &mut linear_dst, &options)
        .map_err(|err| TransformError::EncodeFailed(format!("SIMD resize error: {err}")))?;
    drop(linear_src);

    let mut dst_srgb = FirImage::new(geom.dst_width, geom.dst_height, PixelType::U8x3);
    mapper
        .backward_map(&linear_dst, &mut dst_srgb)
        .map_err(|err| TransformError::EncodeFailed(format!("sRGB backward map error: {err}")))?;

    Ok(ResizedPixels::Rgb8 {
        width: geom.dst_width,
        height: geom.dst_height,
        data: dst_srgb.into_vec(),
    })
}

fn strip_alpha_to_rgb8(rgba: &image::RgbaImage) -> Vec<u8> {
    let raw = rgba.as_raw();
    let mut rgb = Vec::with_capacity((raw.len() / 4) * 3);
    for px in raw.as_chunks::<4>().0 {
        rgb.extend_from_slice(&px[..3]);
    }
    rgb
}

const fn resize_algorithm(is_upscale: bool) -> ResizeAlg {
    if is_upscale {
        ResizeAlg::Convolution(FilterType::CatmullRom)
    } else {
        ResizeAlg::Convolution(FilterType::Lanczos3)
    }
}

/// Decodes a source raster image through all 4 decompression-bomb defense layers:
/// 1. Byte ceiling (`max_upload_bytes`) + magic-byte sniffing (cleanly rejecting AVIF/SVG/PDF).
/// 2. Header-only `imagesize::blob_size` preflight against `max_width`, `max_height`, and `max_decode_pixels`.
/// 3. `image::ImageReader` with `Limits` (`max_image_width`, `max_image_height`, `max_alloc = 128 MiB`).
/// 4. Frame-1 only decode via `into_decoder()` + EXIF orientation applied (metadata stripped on output).
pub fn decode_raster_safe(
    bytes: &[u8],
    file_name: &str,
    config: &MediaConfig,
    max_decode_pixels: u64,
) -> Result<DynamicImage, TransformError> {
    // Layer 1: Payload byte cap + magic-byte sniffing.
    if bytes.is_empty() {
        return Err(TransformError::DecodeFailed(
            "source image payload is empty".to_owned(),
        ));
    }
    if (bytes.len() as u64) > config.max_upload_bytes {
        return Err(TransformError::DecompressionBomb(format!(
            "source payload ({} bytes) exceeds maximum allowed ({} bytes)",
            bytes.len(),
            config.max_upload_bytes
        )));
    }

    let detected_mime = match sniff_mime_type(bytes, file_name) {
        Ok(mime) => mime,
        Err(MediaError::EmptyUpload) => {
            return Err(TransformError::DecodeFailed(
                "source image payload is empty".to_owned(),
            ));
        }
        Err(MediaError::DisallowedMimeType { mime }) => {
            return Err(TransformError::UnsupportedSourceCodec(format!(
                "source MIME type `{mime}` is not a supported raster format"
            )));
        }
        Err(MediaError::MimeMismatch { declared, detected }) => {
            return Err(TransformError::UnsupportedSourceCodec(format!(
                "source MIME mismatch: declared `{declared}` vs detected `{detected}`"
            )));
        }
        Err(other) => {
            return Err(TransformError::DecodeFailed(other.to_string()));
        }
    };

    match detected_mime.as_str() {
        "image/jpeg" | "image/png" | "image/gif" | "image/webp" => {}
        "image/avif" => {
            return Err(TransformError::UnsupportedSourceCodec(
                "AVIF source raster transforms are not supported in default pure-Rust builds"
                    .to_owned(),
            ));
        }
        other => {
            return Err(TransformError::UnsupportedSourceCodec(format!(
                "source MIME type `{other}` cannot be raster-transformed"
            )));
        }
    }

    // Layer 2: Header-only dimension preflight BEFORE pixel allocation.
    let dims = imagesize::blob_size(bytes).map_err(|err| {
        TransformError::DecodeFailed(format!("failed to inspect source image header: {err}"))
    })?;
    let width = u32::try_from(dims.width).map_err(|_| {
        TransformError::DecompressionBomb(format!("source image width {} overflows u32", dims.width))
    })?;
    let height = u32::try_from(dims.height).map_err(|_| {
        TransformError::DecompressionBomb(format!(
            "source image height {} overflows u32",
            dims.height
        ))
    })?;

    if width == 0 || height == 0 {
        return Err(TransformError::DecompressionBomb(
            "source image dimensions must be greater than zero".to_owned(),
        ));
    }

    let effective_pixel_cap = max_decode_pixels.clamp(1, HARD_MAX_DECODE_PIXELS);
    let area = u64::from(width).saturating_mul(u64::from(height));
    if width > config.max_width || height > config.max_height || area > effective_pixel_cap {
        return Err(TransformError::DecompressionBomb(format!(
            "source image {width}x{height} ({area} px) exceeds limits ({}x{}, max {effective_pixel_cap} px)",
            config.max_width, config.max_height
        )));
    }

    // Layer 3: `image::ImageReader` with explicit `Limits`.
    let mut limits = Limits::default();
    limits.max_image_width = Some(config.max_width);
    limits.max_image_height = Some(config.max_height);
    limits.max_alloc = Some(MAX_DECODER_ALLOC_BYTES);

    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|err| TransformError::DecodeFailed(err.to_string()))?;

    match reader.format() {
        Some(ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::Gif | ImageFormat::WebP) => {}
        Some(other) => {
            return Err(TransformError::UnsupportedSourceCodec(format!(
                "unsupported source image format `{other:?}`"
            )));
        }
        None => {
            return Err(TransformError::DecodeFailed(
                "unable to determine source image format".to_owned(),
            ));
        }
    }
    reader.limits(limits);

    // Layer 4: Frame-1 only decode + parser-differential / EXIF orientation dimension checks.
    let mut decoder = reader.into_decoder().map_err(map_image_error)?;
    let (dec_w, dec_h) = decoder.dimensions();
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let swaps_axes = matches!(
        orientation,
        Orientation::Rotate90
            | Orientation::Rotate270
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270FlipH
    );
    let (eff_w, eff_h) = if swaps_axes {
        (dec_h, dec_w)
    } else {
        (dec_w, dec_h)
    };
    let dec_area = u64::from(dec_w).saturating_mul(u64::from(dec_h));
    if dec_w == 0
        || dec_h == 0
        || eff_w > config.max_width
        || eff_h > config.max_height
        || dec_area > effective_pixel_cap
    {
        return Err(TransformError::DecompressionBomb(format!(
            "decoded image {eff_w}x{eff_h} ({dec_area} px) exceeds limits ({}x{}, max {effective_pixel_cap} px)",
            config.max_width, config.max_height
        )));
    }

    let mut img = DynamicImage::from_decoder(decoder).map_err(map_image_error)?;
    img.apply_orientation(orientation);

    Ok(img)
}

fn map_image_error(err: ImageError) -> TransformError {
    match err {
        ImageError::Limits(limit_err) => TransformError::DecompressionBomb(limit_err.to_string()),
        ImageError::Unsupported(unsupported) => {
            TransformError::UnsupportedSourceCodec(unsupported.to_string())
        }
        other => TransformError::DecodeFailed(other.to_string()),
    }
}

/// Encodes resized pixels into the target [`OutputFormat`].
///
/// When `max_output_bytes` is `Some(cap)` and `format == OutputFormat::Jpeg`, automatically steps
/// down JPEG quality through `[75, 65]` whenever the encoded buffer exceeds `cap`.
pub fn encode_pixels(
    pixels: &ResizedPixels,
    format: OutputFormat,
    quality: u8,
    max_output_bytes: Option<usize>,
) -> Result<Vec<u8>, TransformError> {
    match format {
        OutputFormat::Webp => encode_webp(pixels, quality),
        OutputFormat::Avif => encode_avif(pixels, quality),
        OutputFormat::Jpeg => encode_jpeg(pixels, quality, max_output_bytes),
        OutputFormat::Png => encode_png(pixels),
    }
}

fn encode_webp(pixels: &ResizedPixels, quality: u8) -> Result<Vec<u8>, TransformError> {
    let mut out = Vec::new();
    let mut encoder = image_webp::WebPEncoder::new(&mut out);
    let mut params = image_webp::EncoderParams::default();
    if quality < 100 {
        params.use_lossy = true;
        params.lossy_quality = quality.clamp(1, 100);
    } else {
        params.use_lossy = false;
        params.use_predictor_transform = true;
    }
    encoder.set_params(params);

    match pixels {
        ResizedPixels::Rgb8 {
            width,
            height,
            data,
        } => {
            encoder
                .encode(data, *width, *height, image_webp::ColorType::Rgb8)
                .map_err(|err| TransformError::EncodeFailed(format!("webp encode failed: {err}")))?;
        }
        ResizedPixels::Rgba8 {
            width,
            height,
            data,
        } => {
            encoder
                .encode(data, *width, *height, image_webp::ColorType::Rgba8)
                .map_err(|err| TransformError::EncodeFailed(format!("webp encode failed: {err}")))?;
        }
    }
    Ok(out)
}

fn encode_avif(pixels: &ResizedPixels, quality: u8) -> Result<Vec<u8>, TransformError> {
    let (width, height) = pixels.dimensions();
    let area = u64::from(width).saturating_mul(u64::from(height));
    if area > MAX_AVIF_PIXELS {
        return Err(TransformError::AvifDimensionsExceeded {
            width,
            height,
            max_pixels: MAX_AVIF_PIXELS,
        });
    }

    let clamped_q = f32::from(quality).clamp(40.0, 85.0);
    let speed: u8 = if area <= 1_000_000 { 7 } else { 8 };
    let logical_cpus = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1);
    let threads = if area <= 250_000 || logical_cpus <= 2 {
        1
    } else {
        2
    };

    let encoder = ravif::Encoder::new()
        .with_quality(clamped_q)
        .with_alpha_quality(clamped_q)
        .with_speed(speed)
        .with_bit_depth(ravif::BitDepth::Eight)
        .with_alpha_color_mode(ravif::AlphaColorMode::UnassociatedClean)
        .with_num_threads(Some(threads));

    let encoded = match pixels {
        ResizedPixels::Rgb8 {
            width,
            height,
            data,
        } => {
            let rgb_pixels: Vec<ravif::RGB8> = data
                .as_chunks::<3>()
                .0
                .iter()
                .map(|px| ravif::RGB8::new(px[0], px[1], px[2]))
                .collect();
            let img = ravif::Img::new(rgb_pixels.as_slice(), *width as usize, *height as usize);
            encoder.encode_rgb(img)
        }
        ResizedPixels::Rgba8 {
            width,
            height,
            data,
        } => {
            let rgba_pixels: Vec<ravif::RGBA8> = data
                .as_chunks::<4>()
                .0
                .iter()
                .map(|px| ravif::RGBA8::new(px[0], px[1], px[2], px[3]))
                .collect();
            let img = ravif::Img::new(rgba_pixels.as_slice(), *width as usize, *height as usize);
            encoder.encode_rgba(img)
        }
    }
    .map_err(|err| TransformError::EncodeFailed(format!("avif encode failed: {err}")))?;

    Ok(encoded.avif_file)
}

fn encode_jpeg(
    pixels: &ResizedPixels,
    quality: u8,
    max_output_bytes: Option<usize>,
) -> Result<Vec<u8>, TransformError> {
    let (width, height) = pixels.dimensions();
    let flattened: Vec<u8>;
    let rgb_slice: &[u8] = match pixels {
        ResizedPixels::Rgb8 { data, .. } => data.as_slice(),
        ResizedPixels::Rgba8 { data, .. } => {
            flattened = flatten_rgba_on_white(data);
            flattened.as_slice()
        }
    };

    let start_q = quality.clamp(1, 100);
    let mut encoded = encode_jpeg_once(rgb_slice, width, height, start_q)?;

    if let Some(cap) = max_output_bytes
        && encoded.len() > cap
    {
        for step_q in [75u8, 65u8] {
            if step_q < start_q {
                encoded = encode_jpeg_once(rgb_slice, width, height, step_q)?;
                if encoded.len() <= cap {
                    break;
                }
            }
        }
    }

    Ok(encoded)
}

fn encode_jpeg_once(
    rgb: &[u8],
    width: u32,
    height: u32,
    quality: u8,
) -> Result<Vec<u8>, TransformError> {
    let mut out = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut out, quality);
    encoder
        .encode(rgb, width, height, ExtendedColorType::Rgb8)
        .map_err(|err| TransformError::EncodeFailed(format!("jpeg encode failed: {err}")))?;
    Ok(out)
}

fn flatten_rgba_on_white(rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity((rgba.len() / 4) * 3);
    for px in rgba.as_chunks::<4>().0 {
        let a = u16::from(px[3]);
        let inv_a = 255 - a;
        let r = ((u16::from(px[0]) * a + 255 * inv_a + 127) / 255) as u8;
        let g = ((u16::from(px[1]) * a + 255 * inv_a + 127) / 255) as u8;
        let b = ((u16::from(px[2]) * a + 255 * inv_a + 127) / 255) as u8;
        out.extend_from_slice(&[r, g, b]);
    }
    out
}

fn encode_png(pixels: &ResizedPixels) -> Result<Vec<u8>, TransformError> {
    let mut out = Vec::new();
    let encoder = PngEncoder::new_with_quality(&mut out, PngCompression::Fast, PngFilter::Adaptive);
    match pixels {
        ResizedPixels::Rgb8 {
            width,
            height,
            data,
        } => {
            encoder
                .write_image(data, *width, *height, ExtendedColorType::Rgb8)
                .map_err(|err| TransformError::EncodeFailed(format!("png encode failed: {err}")))?;
        }
        ResizedPixels::Rgba8 {
            width,
            height,
            data,
        } => {
            encoder
                .write_image(data, *width, *height, ExtendedColorType::Rgba8)
                .map_err(|err| TransformError::EncodeFailed(format!("png encode failed: {err}")))?;
        }
    }
    Ok(out)
}

/// Output payload and cache metadata returned by [`ImageTransformer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransformedImage {
    /// Encoded derivative bytes.
    pub bytes: Vec<u8>,
    /// Output HTTP `Content-Type` (`image/webp`, `image/avif`, `image/jpeg`, `image/png`).
    pub content_type: &'static str,
    /// Unquoted strong ETag token (BLAKE3 cache key).
    pub etag: String,
    /// Content-addressed 64-character lowercase hex BLAKE3 cache key.
    pub cache_key: String,
    /// Transformed output width in pixels.
    pub width: u32,
    /// Transformed output height in pixels.
    pub height: u32,
    /// `true` if served directly from disk cache (or coalesced singleflight), `false` on fresh compute.
    pub cache_hit: bool,
}

type InFlightResult = Result<TransformedImage, SharedTransformError>;
type InFlightMap = StdMutex<HashMap<String, watch::Sender<Option<InFlightResult>>>>;

struct InFlightGuard {
    map: Arc<InFlightMap>,
    key: String,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.map.lock() {
            guard.remove(&self.key);
        }
    }
}

/// On-the-fly responsive image transformation service with content-addressed BLAKE3 disk cache,
/// two-tier Tokio concurrency isolation, and singleflight miss coalescing.
#[derive(Clone)]
pub struct ImageTransformer {
    media_service: Arc<MediaService>,
    cache_dir: PathBuf,
    config: MediaConfig,
    max_decode_pixels: u64,
    acquire_timeout: Duration,
    general_semaphore: Arc<Semaphore>,
    avif_semaphore: Arc<Semaphore>,
    in_flight: Arc<InFlightMap>,
}

impl std::fmt::Debug for ImageTransformer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImageTransformer")
            .field("cache_dir", &self.cache_dir)
            .field("max_decode_pixels", &self.max_decode_pixels)
            .field("acquire_timeout", &self.acquire_timeout)
            .finish_non_exhaustive()
    }
}

impl ImageTransformer {
    /// Constructs a new [`ImageTransformer`] with CPU-scaled two-tier semaphores:
    /// - General semaphore: `(cpus / 2).clamp(1, 4)`
    /// - AVIF semaphore: `(cpus / 4).clamp(1, 2)`
    #[must_use]
    pub fn new(
        media_service: Arc<MediaService>,
        cache_dir: impl Into<PathBuf>,
        config: MediaConfig,
    ) -> Self {
        let cpus = std::thread::available_parallelism()
            .map(std::num::NonZeroUsize::get)
            .unwrap_or(2);
        let general_permits = (cpus / 2).clamp(1, 4);
        let avif_permits = (cpus / 4).clamp(1, 2);

        let configured_area =
            u64::from(config.max_width).saturating_mul(u64::from(config.max_height));
        let max_decode_pixels = configured_area.clamp(1, HARD_MAX_DECODE_PIXELS);

        Self {
            media_service,
            cache_dir: cache_dir.into(),
            config,
            max_decode_pixels,
            acquire_timeout: SEMAPHORE_ACQUIRE_TIMEOUT,
            general_semaphore: Arc::new(Semaphore::new(general_permits)),
            avif_semaphore: Arc::new(Semaphore::new(avif_permits)),
            in_flight: Arc::new(StdMutex::new(HashMap::new())),
        }
    }

    /// Overrides the source pixel-area ceiling (clamped to `1..=25_000_000`).
    #[must_use]
    pub fn with_max_decode_pixels(mut self, max_pixels: u64) -> Self {
        self.max_decode_pixels = max_pixels.clamp(1, HARD_MAX_DECODE_PIXELS);
        self
    }

    /// Overrides the semaphore acquire timeout (default `10s`).
    #[must_use]
    pub fn with_acquire_timeout(mut self, timeout: Duration) -> Self {
        self.acquire_timeout = timeout;
        self
    }

    /// Overrides semaphore permit counts (clamped to `>= 1`).
    #[must_use]
    pub fn with_permits(mut self, general: usize, avif: usize) -> Self {
        self.general_semaphore = Arc::new(Semaphore::new(general.max(1)));
        self.avif_semaphore = Arc::new(Semaphore::new(avif.max(1)));
        self
    }

    /// Returns the root directory of the content-addressed disk cache.
    #[must_use]
    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    /// Returns the active [`MediaConfig`].
    #[must_use]
    pub fn config(&self) -> &MediaConfig {
        &self.config
    }

    /// Returns a reference to the backing [`MediaService`].
    #[must_use]
    pub fn media_service(&self) -> &Arc<MediaService> {
        &self.media_service
    }

    /// Transforms `asset_path` using a named preset from [`MediaConfig::presets`].
    ///
    /// Automatically enforces the `580 KiB` JPEG size cap for the `"og"` preset.
    pub async fn transform_preset(
        &self,
        preset_name: &str,
        asset_path: &str,
    ) -> Result<TransformedImage, TransformError> {
        let Some(preset) = self.config.presets.get(preset_name) else {
            return Err(TransformError::UnknownPreset(preset_name.to_owned()));
        };
        let params = TransformParams::from_preset(preset, None)?;
        let max_output_bytes = if preset_name == "og" && params.fm == OutputFormat::Jpeg {
            Some(OG_MAX_BYTES)
        } else {
            None
        };
        self.execute_transform(asset_path, params, max_output_bytes)
            .await
    }

    /// Transforms `asset_path` using validated custom [`TransformParams`].
    pub async fn transform_custom(
        &self,
        asset_path: &str,
        params: TransformParams,
    ) -> Result<TransformedImage, TransformError> {
        params.validate(self.config.max_width, self.config.max_height)?;
        self.execute_transform(asset_path, params, None).await
    }

    async fn execute_transform(
        &self,
        asset_path: &str,
        mut params: TransformParams,
        max_output_bytes: Option<usize>,
    ) -> Result<TransformedImage, TransformError> {
        let normalized_path = normalize_asset_rel_path(asset_path)?;
        params.validate(self.config.max_width, self.config.max_height)?;

        // Fail fast on obvious AVIF dimension overflows when Cover specifies exact width & height.
        if params.fm == OutputFormat::Avif
            && matches!(params.fit, MediaFit::Cover)
            && let (Some(w), Some(h)) = (params.w, params.h)
            && u64::from(w).saturating_mul(u64::from(h)) > MAX_AVIF_PIXELS
        {
            return Err(TransformError::AvifDimensionsExceeded {
                width: w,
                height: h,
                max_pixels: MAX_AVIF_PIXELS,
            });
        }

        // Resolve sidecar metadata (focal point + content hash) without touching source bytes yet.
        let sidecar = match self.media_service.get_meta(&normalized_path).await {
            Ok(meta) => meta,
            Err(err) => {
                warn!(
                    path = %normalized_path,
                    error = %err,
                    "ignoring unreadable sidecar metadata during image transform"
                );
                None
            }
        };

        if params.focal.is_none() {
            let resolved_focal = sidecar
                .as_ref()
                .map_or(DEFAULT_FOCAL_POINT, |meta| meta.focal_point);
            params.focal = Some(resolved_focal);
        }

        let mut loaded_source_bytes: Option<Vec<u8>> = None;
        let source_hash = match sidecar.as_ref().and_then(|m| m.content_hash.as_deref()) {
            Some(hash) if !hash.is_empty() => hash.to_owned(),
            _ => {
                let bytes = self.load_source_bytes(&normalized_path).await?;
                let hash = blake3::hash(&bytes).to_hex().to_string();
                loaded_source_bytes = Some(bytes);
                hash
            }
        };

        let cache_key = compute_cache_key(&source_hash, &params, max_output_bytes);
        let rel_cache_path = cache_relative_path(&cache_key, params.fm);

        // 1. Check content-addressed disk cache FIRST before acquiring semaphores.
        if let Some(hit) = self
            .read_disk_cache(&rel_cache_path, &cache_key, params.fm)
            .await?
        {
            return Ok(hit);
        }

        // 2. Singleflight coalescing for concurrent identical cache misses.
        loop {
            let role = {
                let mut map = self
                    .in_flight
                    .lock()
                    .map_err(|_| TransformError::Storage("singleflight lock poisoned".to_owned()))?;
                if let Some(existing_tx) = map.get(&cache_key) {
                    SingleflightRole::Follower(existing_tx.subscribe())
                } else {
                    let (tx, _rx) = watch::channel(None);
                    map.insert(cache_key.clone(), tx.clone());
                    SingleflightRole::Leader(tx)
                }
            };

            match role {
                SingleflightRole::Follower(mut rx) => {
                    let waited = rx
                        .wait_for(Option::is_some)
                        .await
                        .ok()
                        .and_then(|guard| guard.clone());
                    if let Some(result) = waited {
                        return match result {
                            Ok(mut img) => {
                                img.cache_hit = true;
                                Ok(img)
                            }
                            Err(shared_err) => Err(shared_err.into_error()),
                        };
                    }
                    // Leader was cancelled/dropped; re-check cache then retry leadership.
                    if let Some(hit) = self
                        .read_disk_cache(&rel_cache_path, &cache_key, params.fm)
                        .await?
                    {
                        return Ok(hit);
                    }
                }
                SingleflightRole::Leader(tx) => {
                    let _guard = InFlightGuard {
                        map: Arc::clone(&self.in_flight),
                        key: cache_key.clone(),
                    };

                    // Double-check disk cache after winning leadership.
                    if let Some(hit) = self
                        .read_disk_cache(&rel_cache_path, &cache_key, params.fm)
                        .await?
                    {
                        let _ = tx.send(Some(Ok(hit.clone())));
                        return Ok(hit);
                    }

                    let computed = self
                        .compute_and_cache(
                            &normalized_path,
                            loaded_source_bytes.take(),
                            &params,
                            max_output_bytes,
                            &cache_key,
                            &rel_cache_path,
                        )
                        .await;

                    match &computed {
                        Ok(img) => {
                            let _ = tx.send(Some(Ok(img.clone())));
                        }
                        Err(err) => {
                            let _ = tx.send(Some(Err(SharedTransformError::from_error(err))));
                        }
                    }

                    return computed;
                }
            }
        }
    }

    async fn load_source_bytes(&self, normalized_path: &str) -> Result<Vec<u8>, TransformError> {
        let Some(bytes) = self
            .media_service
            .disk()
            .get_bytes(normalized_path, self.config.max_upload_bytes)
            .await?
        else {
            return Err(TransformError::AssetNotFound(normalized_path.to_owned()));
        };
        Ok(bytes)
    }

    async fn read_disk_cache(
        &self,
        rel_cache_path: &str,
        cache_key: &str,
        format: OutputFormat,
    ) -> Result<Option<TransformedImage>, TransformError> {
        let cache_dir = self.cache_dir.clone();
        let rel = rel_cache_path.to_owned();
        let key = cache_key.to_owned();

        tokio::task::spawn_blocking(move || {
            let safe = match SafePath::resolve(&cache_dir, &rel) {
                Ok(safe) => safe,
                Err(stoke_core::fs::SafePathError::InvalidRoot { source, .. })
                    if source.kind() == io::ErrorKind::NotFound =>
                {
                    return Ok(None);
                }
                Err(err) => return Err(TransformError::Storage(err.to_string())),
            };

            let meta = match fs::metadata(safe.as_path()) {
                Ok(m) => m,
                Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(err) => return Err(TransformError::Io(err)),
            };
            if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_DECODER_ALLOC_BYTES {
                tracing::warn!(
                    cache_key = %key,
                    size = meta.len(),
                    "ignoring empty, non-file, or oversized image cache entry"
                );
                return Ok(None);
            }

            let bytes = match fs::read(safe.as_path()) {
                Ok(bytes) => bytes,
                Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(err) => return Err(TransformError::Io(err)),
            };

            let Some((width, height)) = imagesize::blob_size(&bytes).ok().and_then(|d| {
                let w = u32::try_from(d.width).ok()?;
                let h = u32::try_from(d.height).ok()?;
                (w > 0 && h > 0).then_some((w, h))
            }) else {
                tracing::warn!(
                    cache_key = %key,
                    "ignoring corrupt image cache entry; recomputing derivative"
                );
                return Ok(None);
            };

            Ok(Some(TransformedImage {
                bytes,
                content_type: format.mime_type(),
                etag: key.clone(),
                cache_key: key,
                width,
                height,
                cache_hit: true,
            }))
        })
        .await
        .map_err(|err| TransformError::Storage(format!("cache read task failed: {err}")))?
    }

    async fn compute_and_cache(
        &self,
        normalized_path: &str,
        preloaded_bytes: Option<Vec<u8>>,
        params: &TransformParams,
        max_output_bytes: Option<usize>,
        cache_key: &str,
        rel_cache_path: &str,
    ) -> Result<TransformedImage, TransformError> {
        let source_bytes = match preloaded_bytes {
            Some(bytes) => bytes,
            None => self.load_source_bytes(normalized_path).await?,
        };

        // Acquire two-tier concurrency permits under a single shared deadline.
        // Acquire `avif_semaphore` FIRST for AVIF so queued AVIF jobs never hold general permits
        // and starve fast WebP/JPEG/PNG transforms (`R2.2`).
        let deadline = tokio::time::Instant::now() + self.acquire_timeout;

        let avif_permit = if params.fm == OutputFormat::Avif {
            let permit = tokio::time::timeout_at(
                deadline,
                Arc::clone(&self.avif_semaphore).acquire_owned(),
            )
            .await
            .map_err(|_| TransformError::Busy)?
            .map_err(|_| TransformError::Busy)?;
            Some(permit)
        } else {
            None
        };

        let general_permit = tokio::time::timeout_at(
            deadline,
            Arc::clone(&self.general_semaphore).acquire_owned(),
        )
        .await
        .map_err(|_| TransformError::Busy)?
        .map_err(|_| TransformError::Busy)?;

        let file_name = normalized_path
            .rsplit('/')
            .next()
            .unwrap_or(normalized_path)
            .to_owned();
        let config = self.config.clone();
        let max_decode_pixels = self.max_decode_pixels;
        let params_owned = params.clone();
        let cache_dir = self.cache_dir.clone();
        let rel_cache = rel_cache_path.to_owned();
        let key_owned = cache_key.to_owned();

        // Move both semaphore permits INTO the `spawn_blocking` closure so dropping the HTTP future
        // on client disconnect cannot release permits while the uncancellable CPU job continues.
        tokio::task::spawn_blocking(move || {
            let (_general_permit, _avif_permit) = (general_permit, avif_permit);

            let img = decode_raster_safe(&source_bytes, &file_name, &config, max_decode_pixels)?;
            let focal = params_owned.focal.unwrap_or(DEFAULT_FOCAL_POINT);
            let geom = compute_geometry(
                img.width(),
                img.height(),
                params_owned.w,
                params_owned.h,
                params_owned.fit,
                focal,
            );

            // Enforce output bounds for ALL formats BEFORE allocating resize/encode buffers
            // (prevents OOM when single-axis `Cover`/`Contain` scales extreme aspect-ratio strips).
            let effective_pixel_cap = max_decode_pixels.clamp(1, HARD_MAX_DECODE_PIXELS);
            let out_area = u64::from(geom.dst_width).saturating_mul(u64::from(geom.dst_height));
            if geom.dst_width == 0
                || geom.dst_height == 0
                || geom.dst_width > config.max_width
                || geom.dst_height > config.max_height
                || out_area > effective_pixel_cap
            {
                return Err(TransformError::InvalidParams(format!(
                    "computed output dimensions {}x{} ({out_area} px) exceed configured limits ({}x{}, max {effective_pixel_cap} px)",
                    geom.dst_width, geom.dst_height, config.max_width, config.max_height
                )));
            }

            if params_owned.fm == OutputFormat::Webp
                && (geom.dst_width > 16_383 || geom.dst_height > 16_383)
            {
                return Err(TransformError::InvalidParams(format!(
                    "webp output dimensions {}x{} exceed WebP maximum 16383x16383",
                    geom.dst_width, geom.dst_height
                )));
            }

            // Reject AVIF requests exceeding 1920x1080 BEFORE allocating resize/encode buffers.
            if params_owned.fm == OutputFormat::Avif && out_area > MAX_AVIF_PIXELS {
                return Err(TransformError::AvifDimensionsExceeded {
                    width: geom.dst_width,
                    height: geom.dst_height,
                    max_pixels: MAX_AVIF_PIXELS,
                });
            }

            let resized = resize_color_correct(img, geom)?;
            let (out_w, out_h) = resized.dimensions();
            let encoded = encode_pixels(&resized, params_owned.fm, params_owned.q, max_output_bytes)?;

            // Persist atomically to `{cache_dir}/{hash[0..2]}/{hash}.{ext}` via SafePath.
            fs::create_dir_all(&cache_dir)?;
            let safe = SafePath::resolve(&cache_dir, &rel_cache)
                .map_err(|err| TransformError::Storage(err.to_string()))?;
            atomic_write_bytes(safe.as_path(), &encoded)
                .map_err(|err| TransformError::Storage(err.to_string()))?;

            Ok(TransformedImage {
                bytes: encoded,
                content_type: params_owned.fm.mime_type(),
                etag: key_owned.clone(),
                cache_key: key_owned,
                width: out_w,
                height: out_h,
                cache_hit: false,
            })
        })
        .await
        .map_err(|err| TransformError::Storage(format!("image transform worker panicked: {err}")))?
    }
}

enum SingleflightRole {
    Leader(watch::Sender<Option<InFlightResult>>),
    Follower(watch::Receiver<Option<InFlightResult>>),
}

fn compute_cache_key(
    source_hash: &str,
    params: &TransformParams,
    max_output_bytes: Option<usize>,
) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"stoke-transform-v1\n");
    hasher.update(source_hash.as_bytes());
    hasher.update(b"\n");
    hasher.update(params.canonical_query_string().as_bytes());
    if let Some(cap) = max_output_bytes {
        hasher.update(b"\nmax_bytes=");
        hasher.update(cap.to_string().as_bytes());
    }
    hasher.finalize().to_hex().to_string()
}

fn cache_relative_path(cache_key: &str, format: OutputFormat) -> String {
    let prefix = &cache_key[..2];
    format!("{prefix}/{cache_key}.{}", format.extension())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disk::{LocalMediaDisk, MediaDisk};
    use crate::metadata::AssetMetaUpdate;
    use image::{ImageBuffer, Rgb, Rgba};
    use tempfile::TempDir;

    fn make_rgb_png(width: u32, height: u32) -> Vec<u8> {
        let img: ImageBuffer<Rgb<u8>, Vec<u8>> = ImageBuffer::from_fn(width, height, |x, y| {
            let r = ((x * 255) / width.max(1)) as u8;
            let g = ((y * 255) / height.max(1)) as u8;
            let b = (((x + y) * 127) / (width + height).max(1)) as u8;
            Rgb([r, g, b])
        });
        let mut out = Vec::new();
        DynamicImage::ImageRgb8(img)
            .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
            .unwrap();
        out
    }

    fn make_rgba_png(width: u32, height: u32) -> Vec<u8> {
        let img: ImageBuffer<Rgba<u8>, Vec<u8>> = ImageBuffer::from_fn(width, height, |x, _y| {
            if x < width / 2 {
                Rgba([220, 40, 40, 255])
            } else {
                Rgba([0, 0, 0, 0])
            }
        });
        let mut out = Vec::new();
        DynamicImage::ImageRgba8(img)
            .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
            .unwrap();
        out
    }

    /// Generates an image whose left half is pure red and right half is pure blue for focal crop tests.
    fn make_split_color_png(width: u32, height: u32) -> Vec<u8> {
        let img: ImageBuffer<Rgb<u8>, Vec<u8>> = ImageBuffer::from_fn(width, height, |x, _| {
            if x < width / 2 {
                Rgb([240, 10, 10])
            } else {
                Rgb([10, 10, 240])
            }
        });
        let mut out = Vec::new();
        DynamicImage::ImageRgb8(img)
            .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
            .unwrap();
        out
    }

    fn make_noisy_png(width: u32, height: u32) -> Vec<u8> {
        let mut state: u64 = 0x1234_5678_9ABC_DEF0;
        let img: ImageBuffer<Rgb<u8>, Vec<u8>> = ImageBuffer::from_fn(width, height, |_, _| {
            state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            let r = (state >> 56) as u8;
            let g = (state >> 48) as u8;
            let b = (state >> 40) as u8;
            Rgb([r, g, b])
        });
        let mut out = Vec::new();
        DynamicImage::ImageRgb8(img)
            .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
            .unwrap();
        out
    }

    fn make_header_only_png_bomb(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        bytes.extend_from_slice(&13u32.to_be_bytes());
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&[8, 2, 0, 0, 0]);
        bytes.extend_from_slice(&[0, 0, 0, 0]);
        bytes
    }

    fn setup_transformer() -> (TempDir, Arc<MediaService>, ImageTransformer) {
        let dir = TempDir::new().unwrap();
        let assets_dir = dir.path().join("assets");
        let cache_dir = dir.path().join("cache");
        let disk: Arc<dyn MediaDisk> = Arc::new(LocalMediaDisk::new(&assets_dir));
        let config = MediaConfig::default();
        let media_service = Arc::new(MediaService::new("public", disk, config.clone()));
        let transformer = ImageTransformer::new(Arc::clone(&media_service), cache_dir, config);
        (dir, media_service, transformer)
    }

    #[test]
    fn compute_geometry_handles_all_fit_modes_and_focal_points() {
        // Cover: landscape 200x100 into square 100x100 with focal left vs right.
        let left_cover =
            compute_geometry(200, 100, Some(100), Some(100), MediaFit::Cover, [0.0, 0.5]);
        assert_eq!(left_cover.dst_width, 100);
        assert_eq!(left_cover.dst_height, 100);
        assert!((left_cover.crop_box.left - 0.0).abs() < 1e-6);
        assert!((left_cover.crop_box.width - 100.0).abs() < 1e-6);
        assert!(!left_cover.is_upscale);

        let right_cover =
            compute_geometry(200, 100, Some(100), Some(100), MediaFit::Cover, [1.0, 0.5]);
        assert!((right_cover.crop_box.left - 100.0).abs() < 1e-6);

        // Crop: direct 1:1 crop clamped to source dimensions.
        let crop = compute_geometry(200, 100, Some(50), Some(50), MediaFit::Crop, [0.5, 0.5]);
        assert_eq!(crop.dst_width, 50);
        assert_eq!(crop.dst_height, 50);
        assert!((crop.crop_box.left - 75.0).abs() < 1e-6);
        assert!((crop.crop_box.top - 25.0).abs() < 1e-6);
        assert!(!crop.is_upscale);

        // Contain: preserves aspect ratio and allows upscale.
        let contain_up =
            compute_geometry(100, 50, Some(400), Some(400), MediaFit::Contain, [0.5, 0.5]);
        assert_eq!(contain_up.dst_width, 400);
        assert_eq!(contain_up.dst_height, 200);
        assert!(contain_up.is_upscale);

        // Inside: never upscales.
        let inside_no_up =
            compute_geometry(100, 50, Some(400), Some(400), MediaFit::Inside, [0.5, 0.5]);
        assert_eq!(inside_no_up.dst_width, 100);
        assert_eq!(inside_no_up.dst_height, 50);
        assert!(!inside_no_up.is_upscale);
    }

    #[test]
    fn resize_preserves_alpha_and_short_circuits_noop() {
        let rgba_bytes = make_rgba_png(64, 64);
        let config = MediaConfig::default();
        let img = decode_raster_safe(&rgba_bytes, "logo.png", &config, DEFAULT_MAX_DECODE_PIXELS)
            .unwrap();

        // No-op short-circuit keeps RGBA8 verbatim.
        let noop_geom = compute_geometry(64, 64, Some(64), Some(64), MediaFit::Inside, [0.5, 0.5]);
        let noop_px = resize_color_correct(img.clone(), noop_geom).unwrap();
        assert!(matches!(noop_px, ResizedPixels::Rgba8 { width: 64, height: 64, .. }));

        // Downscale transparent image uses linear premultiplied alpha.
        let down_geom = compute_geometry(64, 64, Some(32), Some(32), MediaFit::Cover, [0.5, 0.5]);
        let down_px = resize_color_correct(img, down_geom).unwrap();
        match down_px {
            ResizedPixels::Rgba8 {
                width,
                height,
                data,
            } => {
                assert_eq!((width, height), (32, 32));
                // Left edge pixel should remain opaque red, right edge transparent.
                let left_px = &data[0..4];
                assert!(left_px[0] > 180 && left_px[3] == 255);
                let right_offset = (31 * 4) as usize;
                assert_eq!(data[right_offset + 3], 0);
            }
            ResizedPixels::Rgb8 { .. } => panic!("expected Rgba8 for transparent image"),
        }
    }

    #[test]
    fn decompression_bomb_and_unsupported_codecs_are_rejected_before_decode() {
        let config = MediaConfig::default();

        // Layer 2: 16384x16384 header bomb rejected immediately without allocation.
        let bomb = make_header_only_png_bomb(16_384, 16_384);
        let err = decode_raster_safe(&bomb, "bomb.png", &config, DEFAULT_MAX_DECODE_PIXELS)
            .unwrap_err();
        assert!(
            matches!(err, TransformError::DecompressionBomb(_)),
            "expected DecompressionBomb, got {err:?}"
        );

        // Layer 2: 0x0 header rejected.
        let zero_dim = make_header_only_png_bomb(0, 100);
        let err = decode_raster_safe(&zero_dim, "zero.png", &config, DEFAULT_MAX_DECODE_PIXELS)
            .unwrap_err();
        assert!(matches!(err, TransformError::DecompressionBomb(_)));

        // Unsupported source codecs: PDF, SVG, AVIF.
        let pdf = b"%PDF-1.7\n1 0 obj\n<<>>\nendobj\n";
        assert!(matches!(
            decode_raster_safe(pdf, "doc.pdf", &config, DEFAULT_MAX_DECODE_PIXELS),
            Err(TransformError::UnsupportedSourceCodec(_))
        ));

        let svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"10\" height=\"10\"></svg>";
        assert!(matches!(
            decode_raster_safe(svg, "icon.svg", &config, DEFAULT_MAX_DECODE_PIXELS),
            Err(TransformError::UnsupportedSourceCodec(_))
        ));

        let mut avif = Vec::new();
        avif.extend_from_slice(&24u32.to_be_bytes());
        avif.extend_from_slice(b"ftypavif");
        avif.extend_from_slice(&0u32.to_be_bytes());
        avif.extend_from_slice(b"avifmif1");
        assert!(matches!(
            decode_raster_safe(&avif, "photo.avif", &config, DEFAULT_MAX_DECODE_PIXELS),
            Err(TransformError::UnsupportedSourceCodec(_))
        ));
    }

    #[tokio::test]
    async fn transforms_webp_avif_jpeg_png_and_hits_disk_cache() {
        let (_dir, media_service, transformer) = setup_transformer();
        let src = make_rgb_png(160, 120);
        media_service
            .upload("heroes/banner.png", src, Some("image/png"))
            .await
            .unwrap();

        // 1. Preset transform (`thumb` -> 320x320 webp) misses cache then hits disk cache.
        let first = transformer
            .transform_preset("thumb", "heroes/banner.png")
            .await
            .unwrap();
        assert!(!first.cache_hit);
        assert_eq!(first.content_type, "image/webp");
        assert_eq!((first.width, first.height), (320, 320));
        assert_eq!(first.etag, first.cache_key);
        assert!(first.bytes.starts_with(b"RIFF"));

        let second = transformer
            .transform_preset("thumb", "heroes/banner.png")
            .await
            .unwrap();
        assert!(second.cache_hit);
        assert_eq!(second.bytes, first.bytes);
        assert_eq!(second.etag, first.etag);
        assert_eq!((second.width, second.height), (320, 320));

        // 2. AVIF custom transform succeeds within 1920x1080 ceiling.
        let avif_params = TransformParams {
            w: Some(80),
            h: Some(60),
            fit: MediaFit::Cover,
            fm: OutputFormat::Avif,
            q: 70,
            focal: None,
        };
        let avif_out = transformer
            .transform_custom("heroes/banner.png", avif_params)
            .await
            .unwrap();
        assert_eq!(avif_out.content_type, "image/avif");
        assert_eq!((avif_out.width, avif_out.height), (80, 60));
        assert_eq!(&avif_out.bytes[4..8], b"ftyp");

        // 3. AVIF exceeding 1920x1080 is rejected cleanly.
        let too_big_avif = TransformParams {
            w: Some(2560),
            h: Some(1440),
            fit: MediaFit::Cover,
            fm: OutputFormat::Avif,
            q: 75,
            focal: None,
        };
        assert!(matches!(
            transformer
                .transform_custom("heroes/banner.png", too_big_avif)
                .await,
            Err(TransformError::AvifDimensionsExceeded { .. })
        ));

        // 4. Lossless WebP (`q = 100`) and PNG + JPEG formats.
        for (fm, q, mime) in [
            (OutputFormat::Webp, 100, "image/webp"),
            (OutputFormat::Jpeg, 85, "image/jpeg"),
            (OutputFormat::Png, 82, "image/png"),
        ] {
            let out = transformer
                .transform_custom(
                    "heroes/banner.png",
                    TransformParams {
                        w: Some(64),
                        h: Some(48),
                        fit: MediaFit::Contain,
                        fm,
                        q,
                        focal: None,
                    },
                )
                .await
                .unwrap();
            assert_eq!(out.content_type, mime);
            assert_eq!((out.width, out.height), (64, 48));
        }
    }

    #[tokio::test]
    async fn sidecar_focal_point_affects_crop_and_busts_cache() {
        let (_dir, media_service, transformer) = setup_transformer();
        let split = make_split_color_png(200, 100);
        media_service
            .upload("editorial/split.png", split, Some("image/png"))
            .await
            .unwrap();

        // Focal point on left (red half).
        media_service
            .update_meta(
                "editorial/split.png",
                AssetMetaUpdate::new().with_focal_point([0.1, 0.5]),
            )
            .await
            .unwrap();
        let left_img = transformer
            .transform_custom(
                "editorial/split.png",
                TransformParams {
                    w: Some(50),
                    h: Some(50),
                    fit: MediaFit::Cover,
                    fm: OutputFormat::Png,
                    q: 90,
                    focal: None,
                },
            )
            .await
            .unwrap();
        let left_decoded = image::load_from_memory(&left_img.bytes).unwrap().into_rgb8();
        let left_center = left_decoded.get_pixel(25, 25);
        assert!(left_center[0] > 200 && left_center[2] < 50);

        // Update focal point to right (blue half) -> cache key changes and output turns blue.
        media_service
            .update_meta(
                "editorial/split.png",
                AssetMetaUpdate::new().with_focal_point([0.9, 0.5]),
            )
            .await
            .unwrap();
        let right_img = transformer
            .transform_custom(
                "editorial/split.png",
                TransformParams {
                    w: Some(50),
                    h: Some(50),
                    fit: MediaFit::Cover,
                    fm: OutputFormat::Png,
                    q: 90,
                    focal: None,
                },
            )
            .await
            .unwrap();
        assert_ne!(left_img.cache_key, right_img.cache_key);
        let right_decoded = image::load_from_memory(&right_img.bytes)
            .unwrap()
            .into_rgb8();
        let right_center = right_decoded.get_pixel(25, 25);
        assert!(right_center[2] > 200 && right_center[0] < 50);
    }

    #[tokio::test]
    async fn og_preset_steps_down_jpeg_quality_for_noisy_images() {
        let (_dir, media_service, transformer) = setup_transformer();
        let noisy = make_noisy_png(1200, 630);
        media_service
            .upload("social/noisy.png", noisy, Some("image/png"))
            .await
            .unwrap();

        let og = transformer
            .transform_preset("og", "social/noisy.png")
            .await
            .unwrap();
        assert_eq!(og.content_type, "image/jpeg");
        assert_eq!((og.width, og.height), (1200, 630));
        // Quality step-down should keep size strictly below raw q=85 on high-entropy noise.
        let unstepped = transformer
            .transform_custom(
                "social/noisy.png",
                TransformParams {
                    w: Some(1200),
                    h: Some(630),
                    fit: MediaFit::Cover,
                    fm: OutputFormat::Jpeg,
                    q: 85,
                    focal: None,
                },
            )
            .await
            .unwrap();
        assert!(og.bytes.len() <= unstepped.bytes.len());
    }

    #[tokio::test]
    async fn singleflight_coalesces_concurrent_identical_misses() {
        let (_dir, media_service, transformer) = setup_transformer();
        let src = make_rgb_png(160, 120);
        media_service
            .upload("concurrent/hero.png", src, Some("image/png"))
            .await
            .unwrap();

        let transformer = Arc::new(transformer);
        let mut handles = Vec::new();
        for _ in 0..8 {
            let t = Arc::clone(&transformer);
            handles.push(tokio::spawn(async move {
                t.transform_preset("card", "concurrent/hero.png").await
            }));
        }

        let mut results = Vec::new();
        for h in handles {
            results.push(h.await.unwrap().unwrap());
        }

        let first = &results[0];
        for r in &results {
            assert_eq!(r.cache_key, first.cache_key);
            assert_eq!(r.bytes, first.bytes);
            assert_eq!((r.width, r.height), (800, 600));
        }
    }

    #[tokio::test]
    async fn semaphore_timeout_returns_busy() {
        let (_dir, media_service, transformer) = setup_transformer();
        let src = make_rgb_png(64, 64);
        media_service
            .upload("busy/photo.png", src, Some("image/png"))
            .await
            .unwrap();

        let transformer = transformer
            .with_permits(1, 1)
            .with_acquire_timeout(Duration::from_millis(50));

        // Exhaust the single general permit externally.
        let _held = Arc::clone(&transformer.general_semaphore)
            .acquire_owned()
            .await
            .unwrap();

        let err = transformer
            .transform_preset("thumb", "busy/photo.png")
            .await
            .unwrap_err();
        assert!(matches!(err, TransformError::Busy));
    }

    #[tokio::test]
    async fn jpeg_flattens_rgba_on_white_and_transparent_webp_avif_succeed() {
        let (_dir, media_service, transformer) = setup_transformer();
        let rgba_png = make_rgba_png(64, 64);
        media_service
            .upload("logos/mark.png", rgba_png, Some("image/png"))
            .await
            .unwrap();

        // JPEG flattens transparent right half onto white (#FFFFFF), not black.
        let jpg = transformer
            .transform_custom(
                "logos/mark.png",
                TransformParams {
                    w: Some(32),
                    h: Some(32),
                    fit: MediaFit::Cover,
                    fm: OutputFormat::Jpeg,
                    q: 95,
                    focal: None,
                },
            )
            .await
            .unwrap();
        let decoded_jpg = image::load_from_memory(&jpg.bytes).unwrap().into_rgb8();
        let transparent_side = decoded_jpg.get_pixel(30, 16);
        assert!(
            transparent_side[0] > 240 && transparent_side[1] > 240 && transparent_side[2] > 240,
            "expected white background on JPEG flatten, got {transparent_side:?}"
        );

        // Transparent WebP (lossy + lossless) and transparent AVIF succeed cleanly.
        for (fm, q) in [
            (OutputFormat::Webp, 80),
            (OutputFormat::Webp, 100),
            (OutputFormat::Avif, 70),
        ] {
            let out = transformer
                .transform_custom(
                    "logos/mark.png",
                    TransformParams {
                        w: Some(32),
                        h: Some(32),
                        fit: MediaFit::Cover,
                        fm,
                        q,
                        focal: None,
                    },
                )
                .await
                .unwrap();
            assert_eq!(out.content_type, fm.mime_type());
            assert_eq!((out.width, out.height), (32, 32));
        }
    }

    #[tokio::test]
    async fn reupload_busts_cache_and_path_traversal_is_rejected() {
        let (_dir, media_service, transformer) = setup_transformer();
        media_service
            .upload("dynamic/hero.png", make_rgb_png(80, 60), Some("image/png"))
            .await
            .unwrap();
        let v1 = transformer
            .transform_preset("thumb", "dynamic/hero.png")
            .await
            .unwrap();
        assert!(!v1.cache_hit);

        // Overwrite with different image content -> cache key changes automatically.
        media_service
            .upload(
                "dynamic/hero.png",
                make_split_color_png(80, 60),
                Some("image/png"),
            )
            .await
            .unwrap();
        let v2 = transformer
            .transform_preset("thumb", "dynamic/hero.png")
            .await
            .unwrap();
        assert!(!v2.cache_hit);
        assert_ne!(v1.cache_key, v2.cache_key);

        // Path traversal / reserved `.meta` paths are rejected cleanly.
        for bad_path in ["../secret.png", "heroes/../escape.png", ".meta/hero.png.yaml"] {
            assert!(matches!(
                transformer.transform_preset("thumb", bad_path).await,
                Err(TransformError::InvalidPath(_))
            ));
        }
    }

    #[tokio::test]
    async fn single_axis_extreme_aspect_ratio_and_corrupt_disk_cache_are_handled_safely() {
        let (dir, media_service, transformer) = setup_transformer();

        // Valid tiny 2x2000 strip (4,000 px) passes decode limits, but asking for w=4096 with h=None
        // in Cover/Contain would scale height to 4,096,000 px without an output dimension guard.
        media_service
            .upload("strips/tall.png", make_rgb_png(2, 2000), Some("image/png"))
            .await
            .unwrap();
        let params = TransformParams {
            w: Some(4096),
            h: None,
            fit: MediaFit::Cover,
            fm: OutputFormat::Webp,
            q: 80,
            focal: None,
        };
        let err = transformer
            .transform_custom("strips/tall.png", params)
            .await
            .unwrap_err();
        assert!(
            matches!(err, TransformError::InvalidParams(_)),
            "expected InvalidParams on unbounded derived height, got: {err:?}"
        );

        // Corrupt 0-byte disk cache file must be treated as cache miss and recomputed cleanly.
        media_service
            .upload("cache/photo.png", make_rgb_png(64, 64), Some("image/png"))
            .await
            .unwrap();
        let first = transformer
            .transform_preset("thumb", "cache/photo.png")
            .await
            .unwrap();
        let cache_rel = format!("{}/{}.webp", &first.cache_key[..2], first.cache_key);
        let cache_file = dir.path().join("cache").join(&cache_rel);
        fs::write(&cache_file, b"").unwrap();

        let recovered = transformer
            .transform_preset("thumb", "cache/photo.png")
            .await
            .unwrap();
        assert!(!recovered.cache_hit, "corrupt 0-byte cache file must not be served as HIT");
        assert!(!recovered.bytes.is_empty());
        assert_eq!((recovered.width, recovered.height), (320, 320));
    }
}
