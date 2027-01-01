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
use std::sync::{Arc, Mutex as StdMutex, OnceLock, RwLock};
use std::time::{Duration, Instant, SystemTime};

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
use stoke_core::fs::{SafePath, atomic_write_bytes_unsynced};
use thiserror::Error;
use tokio::sync::{Semaphore, watch};
use tracing::warn;

use crate::disk::{MediaError, MediaService};
use crate::metadata::{
    AssetMeta, DEFAULT_FOCAL_POINT, normalize_asset_rel_path, sidecar_path_for,
};
use crate::signer::{OutputFormat, TransformParams};
use crate::sniff::sniff_mime_type;

/// Default maximum source pixel area (`4096 × 4096 = 16.7 MP`) permitted before full decode.
pub const DEFAULT_MAX_DECODE_PIXELS: u64 = 16_777_216;

/// Hard upper ceiling (`25 MP`) on source pixel area regardless of config overrides.
pub const HARD_MAX_DECODE_PIXELS: u64 = 25_000_000;

/// Decoder memory allocation ceiling (`128 MiB`) enforced via `image::Limits`.
pub const MAX_DECODER_ALLOC_BYTES: u64 = 128 * 1024 * 1024;

/// Maximum permitted output pixel area for on-the-fly AVIF encodes (`1920 × 1080`).
pub const MAX_AVIF_PIXELS: u64 = stoke_core::config::DEFAULT_MAX_AVIF_PIXELS;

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

            let (eff_w, eff_h, eff_raw, eff_crop) =
                pre_crop_u8_pixels(rgba_raw, src_w, src_h, 4, geom);

            let mapper = srgb_mapper();
            let alg = resize_algorithm(geom.is_upscale);
            let options = ResizeOptions::new()
                .resize_alg(alg)
                .crop(eff_crop.left, eff_crop.top, eff_crop.width, eff_crop.height)
                .use_alpha(false);

            let src_srgb = FirImage::from_vec_u8(eff_w, eff_h, eff_raw, PixelType::U8x4)
                .map_err(|err| TransformError::EncodeFailed(format!("resize buffer error: {err}")))?;
            let mut linear_src = FirImage::new(eff_w, eff_h, PixelType::U16x4);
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

    let (eff_w, eff_h, eff_raw, eff_crop) = pre_crop_u8_pixels(rgb_data, src_w, src_h, 3, geom);

    let mapper = srgb_mapper();
    let alg = resize_algorithm(geom.is_upscale);
    let options = ResizeOptions::new()
        .resize_alg(alg)
        .crop(eff_crop.left, eff_crop.top, eff_crop.width, eff_crop.height)
        .use_alpha(false);

    let src_srgb = FirImage::from_vec_u8(eff_w, eff_h, eff_raw, PixelType::U8x3)
        .map_err(|err| TransformError::EncodeFailed(format!("resize buffer error: {err}")))?;
    let mut linear_src = FirImage::new(eff_w, eff_h, PixelType::U16x3);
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

fn pre_crop_u8_pixels(
    raw: Vec<u8>,
    src_w: u32,
    src_h: u32,
    channels: usize,
    geom: ComputedGeometry,
) -> (u32, u32, Vec<u8>, CropBox) {
    let crop_box = geom.crop_box;
    // When the requested crop covers significantly less than the full frame (< 80% area),
    // slice out the bounded u8 sub-rectangle BEFORE running sRGB->linear U16 forward LUT
    // mapping and alpha premultiplication. Account for `fast_image_resize`'s adaptive filter
    // support radius (`support * max(crop_dim / dst_dim, 1.0)`) per axis so Lanczos3 / CatmullRom
    // border filter taps are never truncated on high-ratio downscales.
    let filter_support = if geom.is_upscale { 2.0 } else { 3.0 };
    let scale_x = (crop_box.width / f64::from(geom.dst_width.max(1))).max(1.0);
    let scale_y = (crop_box.height / f64::from(geom.dst_height.max(1))).max(1.0);
    let margin_x = (filter_support * scale_x).ceil() + 1.0;
    let margin_y = (filter_support * scale_y).ceil() + 1.0;
    let x0 = (crop_box.left - margin_x).floor().max(0.0) as u32;
    let y0 = (crop_box.top - margin_y).floor().max(0.0) as u32;
    let x1 = ((crop_box.left + crop_box.width + margin_x).ceil() as u32).min(src_w);
    let y1 = ((crop_box.top + crop_box.height + margin_y).ceil() as u32).min(src_h);

    let sub_w = x1.saturating_sub(x0);
    let sub_h = y1.saturating_sub(y0);
    let src_area = u64::from(src_w).saturating_mul(u64::from(src_h));
    let sub_area = u64::from(sub_w).saturating_mul(u64::from(sub_h));
    if sub_w == 0 || sub_h == 0 || sub_area.saturating_mul(5) >= src_area.saturating_mul(4) {
        return (src_w, src_h, raw, crop_box);
    }

    let row_stride = src_w as usize * channels;
    let sub_row_bytes = sub_w as usize * channels;
    let x_offset = x0 as usize * channels;
    let mut cropped = Vec::with_capacity(sub_row_bytes * sub_h as usize);
    for y in y0..y1 {
        let start = y as usize * row_stride + x_offset;
        cropped.extend_from_slice(&raw[start..start + sub_row_bytes]);
    }

    let adj_left = (crop_box.left - f64::from(x0)).max(0.0);
    let adj_top = (crop_box.top - f64::from(y0)).max(0.0);
    let adjusted_crop = CropBox {
        left: adj_left,
        top: adj_top,
        width: crop_box.width.min((f64::from(sub_w) - adj_left).max(0.0)),
        height: crop_box.height.min((f64::from(sub_h) - adj_top).max(0.0)),
    };
    (sub_w, sub_h, cropped, adjusted_crop)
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

    // Layer 2: Header-only `imagesize::blob_size` preflight BEFORE pixel allocation or decoder init.
    // Raw axes are bounded by `max(max_width, max_height)` here so EXIF 90/270-rotated photos are
    // not prematurely rejected under asymmetric limits; Layer 4 enforces exact oriented
    // `max_width` × `max_height` right after reading the decoder's EXIF orientation and before
    // allocating pixel buffers.
    let header = imagesize::blob_size(bytes).map_err(|err| {
        TransformError::DecodeFailed(format!("failed to inspect source image header: {err}"))
    })?;
    let raw_w = u32::try_from(header.width).unwrap_or(u32::MAX);
    let raw_h = u32::try_from(header.height).unwrap_or(u32::MAX);
    if raw_w == 0 || raw_h == 0 {
        return Err(TransformError::DecompressionBomb(
            "source image header reports zero dimensions".to_owned(),
        ));
    }

    let effective_pixel_cap = max_decode_pixels.clamp(1, HARD_MAX_DECODE_PIXELS);
    let area = u64::from(raw_w).saturating_mul(u64::from(raw_h));
    let max_side = config.max_width.max(config.max_height);
    if raw_w > max_side || raw_h > max_side || area > effective_pixel_cap {
        return Err(TransformError::DecompressionBomb(format!(
            "source image {raw_w}x{raw_h} ({area} px) exceeds limits ({}x{}, max {effective_pixel_cap} px)",
            config.max_width, config.max_height
        )));
    }

    // Layer 3: `image::ImageReader` with explicit `Limits` (allow raw swapped axes up to `max_side`;
    // Layer 4 enforces exact oriented `max_width` x `max_height` before decoding pixels).
    let mut limits = Limits::default();
    limits.max_image_width = Some(max_side);
    limits.max_image_height = Some(max_side);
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
    encode_pixels_with_limits(pixels, format, quality, max_output_bytes, MAX_AVIF_PIXELS)
}

/// Encodes resized pixels into `format` using an explicit AVIF pixel area limit.
pub fn encode_pixels_with_limits(
    pixels: &ResizedPixels,
    format: OutputFormat,
    quality: u8,
    max_output_bytes: Option<usize>,
    max_avif_pixels: u64,
) -> Result<Vec<u8>, TransformError> {
    match format {
        OutputFormat::Webp => encode_webp(pixels, quality),
        OutputFormat::Avif => encode_avif(pixels, quality, max_avif_pixels),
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

fn encode_avif(
    pixels: &ResizedPixels,
    quality: u8,
    max_avif_pixels: u64,
) -> Result<Vec<u8>, TransformError> {
    let effective_max = max_avif_pixels.clamp(1, stoke_core::config::HARD_MAX_AVIF_PIXELS);
    let (width, height) = pixels.dimensions();
    let area = u64::from(width).saturating_mul(u64::from(height));
    if area > effective_max {
        return Err(TransformError::AvifDimensionsExceeded {
            width,
            height,
            max_pixels: effective_max,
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

/// Outcome returned by conditional transform methods that support zero-body-read HTTP `304`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransformOutcome {
    /// Full transformed image bytes and metadata.
    Full(TransformedImage),
    /// Client `If-None-Match` already matches the verified on-disk cached derivative.
    NotModified {
        /// Unquoted strong ETag token (BLAKE3 cache key).
        etag: String,
        /// Always `true` when short-circuited from a verified disk cache entry.
        cache_hit: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LocalSidecarFingerprint {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    ctime_secs: i64,
    #[cfg(unix)]
    ctime_nanos: i64,
}

#[derive(Debug, Clone)]
enum CachedSidecarEntry {
    Local {
        path: PathBuf,
        fingerprint: Option<LocalSidecarFingerprint>,
        meta: Option<Arc<AssetMeta>>,
    },
    Remote {
        cached_at: Instant,
        meta: Option<Arc<AssetMeta>>,
    },
}

const MAX_TRANSFORMER_SIDECAR_CACHE_ENTRIES: usize = 2_048;
const MAX_TRANSFORMER_DIMS_CACHE_ENTRIES: usize = 4_096;
const REMOTE_TRANSFORMER_SIDECAR_TTL: Duration = Duration::from_secs(60);

fn local_sidecar_fingerprint(path: &Path) -> Option<LocalSidecarFingerprint> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    #[cfg(unix)]
    let (ino, ctime_secs, ctime_nanos) = {
        use std::os::unix::fs::MetadataExt;
        (meta.ino(), meta.ctime(), meta.ctime_nsec())
    };
    Some(LocalSidecarFingerprint {
        len: meta.len(),
        modified: meta.modified().ok(),
        #[cfg(unix)]
        ino,
        #[cfg(unix)]
        ctime_secs,
        #[cfg(unix)]
        ctime_nanos,
    })
}

/// Default high-quality setting used when saving cropped JPEG and WebP assets.
pub const CROP_ENCODE_QUALITY: u8 = 92;

/// Validated normalized crop rectangle (`0.0..=1.0` fractions of the EXIF-oriented image)
/// and target output dimensions for [`ImageTransformer::crop_asset`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CropRequest {
    /// Left edge as a `0.0..=1.0` fraction of the oriented source width.
    pub x: f64,
    /// Top edge as a `0.0..=1.0` fraction of the oriented source height.
    pub y: f64,
    /// Width as a `(0.0, 1.0]` fraction of the oriented source width.
    pub width: f64,
    /// Height as a `(0.0, 1.0]` fraction of the oriented source height.
    pub height: f64,
    /// Target output width in pixels (`1..=max_width`, never larger than source crop).
    pub output_width: u32,
    /// Target output height in pixels (`1..=max_height`, never larger than source crop).
    pub output_height: u32,
}

/// Output bytes and geometry produced by [`ImageTransformer::crop_asset`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CroppedImage {
    /// Encoded image bytes in the original source format.
    pub bytes: Vec<u8>,
    /// Preserved source raster format (`Jpeg`, `Png`, or `Webp`).
    pub format: OutputFormat,
    /// Saved output width in pixels.
    pub width: u32,
    /// Saved output height in pixels.
    pub height: u32,
    /// EXIF-oriented source image width in pixels.
    pub source_width: u32,
    /// EXIF-oriented source image height in pixels.
    pub source_height: u32,
}

/// Raw and EXIF-oriented pixel dimensions: `((raw_width, raw_height), (oriented_width, oriented_height))`.
pub type OrientedRasterDimensions = ((u32, u32), (u32, u32));

/// Inspects raw and EXIF-oriented `(width, height)` for raster image bytes without decoding pixels.
///
/// Returns `Ok(((raw_w, raw_h), (oriented_w, oriented_h)))`. When the image container has no
/// readable EXIF orientation (for example AVIF or minimal header-only fixtures), oriented
/// dimensions fall back to the raw header dimensions from `imagesize::blob_size`.
pub fn inspect_oriented_raster_dimensions(bytes: &[u8]) -> Result<OrientedRasterDimensions, MediaError> {
    let dims = imagesize::blob_size(bytes)
        .map_err(|err| MediaError::UnsupportedImageDimensions(err.to_string()))?;
    let raw_w = u32::try_from(dims.width).map_err(|_| {
        MediaError::UnsupportedImageDimensions("image width exceeds u32".to_owned())
    })?;
    let raw_h = u32::try_from(dims.height).map_err(|_| {
        MediaError::UnsupportedImageDimensions("image height exceeds u32".to_owned())
    })?;
    if raw_w == 0 || raw_h == 0 {
        return Err(MediaError::UnsupportedImageDimensions(
            "image dimensions must be greater than zero".to_owned(),
        ));
    }

    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_DECODER_ALLOC_BYTES);
    let swaps_axes = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()
        .and_then(|mut reader| {
            reader.limits(limits);
            reader.into_decoder().ok()
        })
        .and_then(|mut decoder| decoder.orientation().ok())
        .is_some_and(|orientation| {
            matches!(
                orientation,
                Orientation::Rotate90
                    | Orientation::Rotate270
                    | Orientation::Rotate90FlipH
                    | Orientation::Rotate270FlipH
            )
        });

    let oriented = if swaps_axes {
        (raw_h, raw_w)
    } else {
        (raw_w, raw_h)
    };
    Ok(((raw_w, raw_h), oriented))
}

/// Projects a source focal point (`0.0..=1.0`) into its relative position inside a normalized
/// crop rectangle (`x`, `y`, `width`, `height` in `0.0..=1.0`), clamped to `0.0..=1.0`.
#[must_use]
pub fn project_focal_point_to_crop(
    focal: [f32; 2],
    crop_x: f64,
    crop_y: f64,
    crop_w: f64,
    crop_h: f64,
) -> [f32; 2] {
    if !crop_x.is_finite()
        || !crop_y.is_finite()
        || !crop_w.is_finite()
        || !crop_h.is_finite()
        || crop_w <= 0.0
        || crop_h <= 0.0
    {
        return DEFAULT_FOCAL_POINT;
    }
    let fx = f64::from(focal[0]).clamp(0.0, 1.0);
    let fy = f64::from(focal[1]).clamp(0.0, 1.0);
    let nx = ((fx - crop_x) / crop_w).clamp(0.0, 1.0);
    let ny = ((fy - crop_y) / crop_h).clamp(0.0, 1.0);
    let rx = (nx * 10_000.0).round() / 10_000.0;
    let ry = (ny * 10_000.0).round() / 10_000.0;
    #[allow(clippy::cast_possible_truncation)]
    [rx as f32, ry as f32]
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

#[derive(Debug, Clone)]
struct CachedCanonicalDir {
    path: PathBuf,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}

impl CachedCanonicalDir {
    fn from_dir(dir: &Path) -> Option<Self> {
        let canon = fs::canonicalize(dir).ok()?;
        let meta = fs::symlink_metadata(&canon).ok()?;
        if !meta.file_type().is_dir() || meta.file_type().is_symlink() {
            return None;
        }
        #[cfg(unix)]
        let (dev, ino) = {
            use std::os::unix::fs::MetadataExt;
            (meta.dev(), meta.ino())
        };
        Some(Self {
            path: canon,
            #[cfg(unix)]
            dev,
            #[cfg(unix)]
            ino,
        })
    }

    fn matches_live(&self, raw_dir: &Path) -> bool {
        let Ok(canon_meta) = fs::symlink_metadata(&self.path) else {
            return false;
        };
        if !canon_meta.file_type().is_dir() || canon_meta.file_type().is_symlink() {
            return false;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if canon_meta.dev() != self.dev || canon_meta.ino() != self.ino {
                return false;
            }
            let Ok(raw_meta) = fs::metadata(raw_dir) else {
                return false;
            };
            raw_meta.file_type().is_dir()
                && raw_meta.dev() == self.dev
                && raw_meta.ino() == self.ino
        }
        #[cfg(not(unix))]
        {
            fs::canonicalize(raw_dir).is_ok_and(|p| p == self.path)
        }
    }
}

/// On-the-fly responsive image transformation service with content-addressed BLAKE3 disk cache,
/// two-tier Tokio concurrency isolation, and singleflight miss coalescing.
#[derive(Clone)]
pub struct ImageTransformer {
    media_service: Arc<MediaService>,
    cache_dir: PathBuf,
    canonical_cache_dir: Arc<RwLock<Option<CachedCanonicalDir>>>,
    config: MediaConfig,
    max_decode_pixels: u64,
    acquire_timeout: Duration,
    general_semaphore: Arc<Semaphore>,
    avif_semaphore: Arc<Semaphore>,
    in_flight: Arc<InFlightMap>,
    sidecar_cache: Arc<RwLock<HashMap<String, CachedSidecarEntry>>>,
    disk_cache_dims: Arc<RwLock<HashMap<String, (u32, u32)>>>,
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
            canonical_cache_dir: Arc::new(RwLock::new(None)),
            config,
            max_decode_pixels,
            acquire_timeout: SEMAPHORE_ACQUIRE_TIMEOUT,
            general_semaphore: Arc::new(Semaphore::new(general_permits)),
            avif_semaphore: Arc::new(Semaphore::new(avif_permits)),
            in_flight: Arc::new(StdMutex::new(HashMap::new())),
            sidecar_cache: Arc::new(RwLock::new(HashMap::new())),
            disk_cache_dims: Arc::new(RwLock::new(HashMap::new())),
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

    /// Invalidates cached sidecar metadata for `asset_path` (or all entries when `None`).
    pub fn invalidate_sidecar_cache(&self, asset_path: Option<&str>) {
        if let Ok(mut guard) = self.sidecar_cache.write() {
            match asset_path.and_then(|p| normalize_asset_rel_path(p).ok()) {
                Some(clean) => {
                    guard.remove(&clean);
                }
                None => guard.clear(),
            }
        }
    }

    /// Transforms `asset_path` using a named preset from [`MediaConfig::presets`].
    ///
    /// Automatically enforces the `580 KiB` JPEG size cap for the `"og"` preset.
    pub async fn transform_preset(
        &self,
        preset_name: &str,
        asset_path: &str,
    ) -> Result<TransformedImage, TransformError> {
        match self
            .transform_preset_conditional(preset_name, asset_path, |_| false)
            .await?
        {
            TransformOutcome::Full(img) => Ok(img),
            TransformOutcome::NotModified { .. } => unreachable!("predicate always returned false"),
        }
    }

    /// Like [`Self::transform_preset`], but short-circuits to [`TransformOutcome::NotModified`]
    /// without reading cached derivative bytes from disk when `matches_if_none_match(&etag)` is
    /// `true` and the verified derivative exists on disk.
    pub async fn transform_preset_conditional<F>(
        &self,
        preset_name: &str,
        asset_path: &str,
        matches_if_none_match: F,
    ) -> Result<TransformOutcome, TransformError>
    where
        F: Fn(&str) -> bool,
    {
        let Some(preset) = self.config.presets.get(preset_name) else {
            return Err(TransformError::UnknownPreset(preset_name.to_owned()));
        };
        let params = TransformParams::from_preset(preset, None)?;
        let max_output_bytes = if preset_name == "og" && params.fm == OutputFormat::Jpeg {
            Some(OG_MAX_BYTES)
        } else {
            None
        };
        self.execute_transform_conditional(
            asset_path,
            params,
            max_output_bytes,
            matches_if_none_match,
        )
        .await
    }

    /// Transforms `asset_path` using validated custom [`TransformParams`].
    pub async fn transform_custom(
        &self,
        asset_path: &str,
        params: TransformParams,
    ) -> Result<TransformedImage, TransformError> {
        match self
            .transform_custom_conditional(asset_path, params, |_| false)
            .await?
        {
            TransformOutcome::Full(img) => Ok(img),
            TransformOutcome::NotModified { .. } => unreachable!("predicate always returned false"),
        }
    }

    /// Like [`Self::transform_custom`], but short-circuits to [`TransformOutcome::NotModified`]
    /// without reading cached derivative bytes from disk when `matches_if_none_match(&etag)` is
    /// `true` and the verified derivative exists on disk.
    pub async fn transform_custom_conditional<F>(
        &self,
        asset_path: &str,
        params: TransformParams,
        matches_if_none_match: F,
    ) -> Result<TransformOutcome, TransformError>
    where
        F: Fn(&str) -> bool,
    {
        params.validate(self.config.max_width, self.config.max_height)?;
        self.execute_transform_conditional(asset_path, params, None, matches_if_none_match)
            .await
    }

    /// Crops the original stored asset at `asset_path` using normalized `0.0..=1.0` coordinates
    /// relative to the EXIF-oriented image, preserving the original format (JPEG, PNG, or WebP)
    /// and never enlarging past the cropped source region.
    ///
    /// Reuses [`decode_raster_safe`], [`resize_color_correct`], and [`encode_pixels`] inside
    /// the transformer's existing concurrency semaphore and `tokio::task::spawn_blocking`.
    pub async fn crop_asset(
        &self,
        asset_path: &str,
        crop: CropRequest,
    ) -> Result<CroppedImage, TransformError> {
        let normalized_path = normalize_asset_rel_path(asset_path)?;
        validate_crop_request_pre_decode(&crop, &self.config, self.max_decode_pixels)?;

        let source_bytes = self.load_source_bytes(&normalized_path).await?;
        let file_name = normalized_path
            .rsplit('/')
            .next()
            .unwrap_or(&normalized_path)
            .to_owned();

        let detected_mime = sniff_mime_type(&source_bytes, &file_name).map_err(|err| match err {
            MediaError::EmptyUpload => {
                TransformError::DecodeFailed("source image payload is empty".to_owned())
            }
            MediaError::DisallowedMimeType { mime } => TransformError::UnsupportedSourceCodec(
                format!("source MIME type `{mime}` cannot be cropped"),
            ),
            MediaError::MimeMismatch { declared, detected } => {
                TransformError::UnsupportedSourceCodec(format!(
                    "source MIME mismatch: declared `{declared}` vs detected `{detected}`"
                ))
            }
            other => TransformError::DecodeFailed(other.to_string()),
        })?;

        let (format, quality) = match detected_mime.as_str() {
            "image/jpeg" => (OutputFormat::Jpeg, CROP_ENCODE_QUALITY),
            "image/png" => (OutputFormat::Png, 100u8),
            "image/webp" => (OutputFormat::Webp, CROP_ENCODE_QUALITY),
            other => {
                return Err(TransformError::UnsupportedSourceCodec(format!(
                    "cropping is only supported for JPEG, PNG, and WebP (got `{other}`)"
                )));
            }
        };

        if format == OutputFormat::Webp
            && (crop.output_width > 16_383 || crop.output_height > 16_383)
        {
            return Err(TransformError::InvalidParams(format!(
                "webp output dimensions {}x{} exceed WebP maximum 16383x16383",
                crop.output_width, crop.output_height
            )));
        }

        let general_permit = tokio::time::timeout(
            self.acquire_timeout,
            Arc::clone(&self.general_semaphore).acquire_owned(),
        )
        .await
        .map_err(|_| TransformError::Busy)?
        .map_err(|_| TransformError::Busy)?;

        let config = self.config.clone();
        let max_decode_pixels = self.max_decode_pixels;

        tokio::task::spawn_blocking(move || {
            let _permit = general_permit;

            let img = decode_raster_safe(&source_bytes, &file_name, &config, max_decode_pixels)?;
            let (src_w, src_h) = (img.width(), img.height());

            if crop.output_width > src_w || crop.output_height > src_h {
                return Err(TransformError::InvalidParams(format!(
                    "output dimensions {}x{} cannot exceed oriented source image dimensions {}x{}",
                    crop.output_width, crop.output_height, src_w, src_h
                )));
            }

            let sw = f64::from(src_w);
            let sh = f64::from(src_h);
            let left = (crop.x * sw).clamp(0.0, sw);
            let top = (crop.y * sh).clamp(0.0, sh);
            let right = ((crop.x + crop.width).min(1.0) * sw).clamp(left, sw);
            let bottom = ((crop.y + crop.height).min(1.0) * sh).clamp(top, sh);
            let box_w = right - left;
            let box_h = bottom - top;

            if box_w < 1.0 || box_h < 1.0 {
                return Err(TransformError::InvalidParams(
                    "crop rectangle must cover at least 1x1 pixels".to_owned(),
                ));
            }

            // Allow a sub-pixel floating-point tolerance (0.5 px) for exact rational fractions
            // like `1000 / 1500`, while rejecting any genuine enlargement (>= 1 px).
            if f64::from(crop.output_width) > box_w + 0.5
                || f64::from(crop.output_height) > box_h + 0.5
            {
                return Err(TransformError::InvalidParams(format!(
                    "output dimensions {}x{} cannot enlarge the selected crop area ({:.1}x{:.1} px)",
                    crop.output_width, crop.output_height, box_w, box_h
                )));
            }

            let geom = ComputedGeometry {
                dst_width: crop.output_width,
                dst_height: crop.output_height,
                crop_box: CropBox {
                    left,
                    top,
                    width: box_w,
                    height: box_h,
                },
                is_upscale: false,
            };

            let resized = resize_color_correct(img, geom)?;
            let (out_w, out_h) = resized.dimensions();
            // `image-webp` v0.2's lossy encoder only handles opaque pixels; use lossless VP8L
            // when transparent pixels are present so WebP transparency is always preserved.
            let effective_quality = match (&format, &resized) {
                (OutputFormat::Webp, ResizedPixels::Rgba8 { .. }) => 100,
                _ => quality,
            };
            let encoded = encode_pixels(&resized, format, effective_quality, None)?;

            Ok(CroppedImage {
                bytes: encoded,
                format,
                width: out_w,
                height: out_h,
                source_width: src_w,
                source_height: src_h,
            })
        })
        .await
        .map_err(|err| TransformError::Storage(format!("image crop worker panicked: {err}")))?
    }

    async fn load_cached_sidecar(&self, normalized_path: &str) -> Option<Arc<AssetMeta>> {
        let local_sidecar_path = sidecar_path_for(normalized_path)
            .ok()
            .and_then(|rel| self.media_service.disk().local_path(&rel));

        if let Some(ref local_path) = local_sidecar_path {
            let path_before = local_path.clone();
            let current_fp = tokio::task::spawn_blocking(move || local_sidecar_fingerprint(&path_before))
                .await
                .ok()
                .flatten();
            if let Ok(guard) = self.sidecar_cache.read()
                && let Some(CachedSidecarEntry::Local {
                    path,
                    fingerprint,
                    meta,
                }) = guard.get(normalized_path)
                && path == local_path
                && *fingerprint == current_fp
            {
                return meta.clone();
            }

            let loaded = match self.media_service.get_meta(normalized_path).await {
                Ok(meta) => meta.map(Arc::new),
                Err(err) => {
                    warn!(
                        path = %normalized_path,
                        error = %err,
                        "ignoring unreadable sidecar metadata during image transform"
                    );
                    return None;
                }
            };

            let path_after = local_path.clone();
            let after_fp = tokio::task::spawn_blocking(move || local_sidecar_fingerprint(&path_after))
                .await
                .ok()
                .flatten();

            // Guard against TOCTOU (sidecar created/deleted/modified across `get_meta().await`):
            // only cache when the before/after fingerprints agree and match `loaded.is_some()`.
            if after_fp == current_fp
                && after_fp.is_some() == loaded.is_some()
                && let Ok(mut guard) = self.sidecar_cache.write()
            {
                if guard.len() >= MAX_TRANSFORMER_SIDECAR_CACHE_ENTRIES {
                    guard.clear();
                }
                guard.insert(
                    normalized_path.to_owned(),
                    CachedSidecarEntry::Local {
                        path: local_path.clone(),
                        fingerprint: after_fp,
                        meta: loaded.clone(),
                    },
                );
            }
            return loaded;
        }

        let now = Instant::now();
        if let Ok(guard) = self.sidecar_cache.read()
            && let Some(CachedSidecarEntry::Remote { cached_at, meta }) =
                guard.get(normalized_path)
            && now.saturating_duration_since(*cached_at) < REMOTE_TRANSFORMER_SIDECAR_TTL
        {
            return meta.clone();
        }

        let loaded = match self.media_service.get_meta(normalized_path).await {
            Ok(meta) => meta.map(Arc::new),
            Err(err) => {
                warn!(
                    path = %normalized_path,
                    error = %err,
                    "ignoring unreadable sidecar metadata during image transform"
                );
                return None;
            }
        };

        if let Ok(mut guard) = self.sidecar_cache.write() {
            if guard.len() >= MAX_TRANSFORMER_SIDECAR_CACHE_ENTRIES {
                guard.clear();
            }
            guard.insert(
                normalized_path.to_owned(),
                CachedSidecarEntry::Remote {
                    cached_at: now,
                    meta: loaded.clone(),
                },
            );
        }
        loaded
    }

    async fn execute_transform_conditional<F>(
        &self,
        asset_path: &str,
        mut params: TransformParams,
        max_output_bytes: Option<usize>,
        matches_if_none_match: F,
    ) -> Result<TransformOutcome, TransformError>
    where
        F: Fn(&str) -> bool,
    {
        let normalized_path = normalize_asset_rel_path(asset_path)?;
        params.validate(self.config.max_width, self.config.max_height)?;

        let max_avif_pixels = self
            .config
            .max_avif_pixels
            .clamp(1, stoke_core::config::HARD_MAX_AVIF_PIXELS);
        // Fail fast on obvious AVIF dimension overflows when Cover specifies exact width & height.
        if params.fm == OutputFormat::Avif
            && matches!(params.fit, MediaFit::Cover)
            && let (Some(w), Some(h)) = (params.w, params.h)
            && u64::from(w).saturating_mul(u64::from(h)) > max_avif_pixels
        {
            return Err(TransformError::AvifDimensionsExceeded {
                width: w,
                height: h,
                max_pixels: max_avif_pixels,
            });
        }

        // Resolve sidecar metadata (focal point + content hash) via fingerprint-validated cache.
        let sidecar = self.load_cached_sidecar(&normalized_path).await;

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

        // 0. Fast-path HTTP 304 Not Modified: when the client already holds `cache_key` and the
        //    content-addressed file exists on disk (non-empty regular file), return 304 without
        //    reading the derivative bytes into memory.
        if matches_if_none_match(&cache_key) && self.disk_cache_exists(&rel_cache_path).await? {
            return Ok(TransformOutcome::NotModified {
                etag: cache_key,
                cache_hit: true,
            });
        }

        // 1. Check content-addressed disk cache FIRST before acquiring semaphores.
        if let Some(hit) = self
            .read_disk_cache(&rel_cache_path, &cache_key, params.fm)
            .await?
        {
            return Ok(TransformOutcome::Full(hit));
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
                                Ok(TransformOutcome::Full(img))
                            }
                            Err(shared_err) => Err(shared_err.into_error()),
                        };
                    }
                    // Leader was cancelled/dropped; re-check cache then retry leadership.
                    if let Some(hit) = self
                        .read_disk_cache(&rel_cache_path, &cache_key, params.fm)
                        .await?
                    {
                        return Ok(TransformOutcome::Full(hit));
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
                        return Ok(TransformOutcome::Full(hit));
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

                    return computed.map(TransformOutcome::Full);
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

    fn resolve_cached_file_path(
        &self,
        rel_cache_path: &str,
    ) -> Result<Option<(PathBuf, fs::Metadata)>, TransformError> {
        let cached_root = self
            .canonical_cache_dir
            .read()
            .ok()
            .and_then(|guard| guard.clone());

        if let Some(cached) = cached_root {
            if cached.matches_live(&self.cache_dir) {
                // `rel_cache_path` is strictly `{hex2}/{hex64}.{ext}` generated by `cache_relative_path`;
                // verify both the shard parent directory and target file via `symlink_metadata` so
                // neither intermediate shard symlinks nor leaf symlinks are ever followed.
                let candidate = cached.path.join(rel_cache_path);
                let parent_ok = candidate.parent().is_some_and(|parent| {
                    parent == cached.path
                        || matches!(
                            fs::symlink_metadata(parent),
                            Ok(m) if m.file_type().is_dir() && !m.file_type().is_symlink()
                        )
                });
                if !parent_ok {
                    return Ok(None);
                }
                return match fs::symlink_metadata(&candidate) {
                    Ok(meta) if meta.file_type().is_file() => Ok(Some((candidate, meta))),
                    Ok(_) => Ok(None),
                    Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
                    Err(err) => Err(TransformError::Io(err)),
                };
            }
            // Cache root disappeared, was recreated, or was retargeted: clear stale entry and
            // fall back to full `SafePath::resolve`.
            if let Ok(mut guard) = self.canonical_cache_dir.write() {
                *guard = None;
            }
        }

        match SafePath::resolve(&self.cache_dir, rel_cache_path) {
            Ok(safe) => {
                if let Some(fresh) = CachedCanonicalDir::from_dir(&self.cache_dir)
                    && let Ok(mut guard) = self.canonical_cache_dir.write()
                {
                    *guard = Some(fresh);
                }
                let path = safe.into_path_buf();
                match fs::symlink_metadata(&path) {
                    Ok(meta) => Ok(Some((path, meta))),
                    Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
                    Err(err) => Err(TransformError::Io(err)),
                }
            }
            Err(stoke_core::fs::SafePathError::InvalidRoot { source, .. })
                if source.kind() == io::ErrorKind::NotFound =>
            {
                Ok(None)
            }
            Err(err) => Err(TransformError::Storage(err.to_string())),
        }
    }

    async fn disk_cache_exists(&self, rel_cache_path: &str) -> Result<bool, TransformError> {
        let this = self.clone();
        let rel = rel_cache_path.to_owned();
        tokio::task::spawn_blocking(move || {
            let Some((_path, meta)) = this.resolve_cached_file_path(&rel)? else {
                return Ok(false);
            };
            Ok(meta.file_type().is_file()
                && meta.len() > 0
                && meta.len() <= MAX_DECODER_ALLOC_BYTES)
        })
        .await
        .map_err(|err| TransformError::Storage(format!("cache stat task failed: {err}")))?
    }

    async fn read_disk_cache(
        &self,
        rel_cache_path: &str,
        cache_key: &str,
        format: OutputFormat,
    ) -> Result<Option<TransformedImage>, TransformError> {
        let this = self.clone();
        let rel = rel_cache_path.to_owned();
        let key = cache_key.to_owned();

        tokio::task::spawn_blocking(move || {
            let Some((path, meta)) = this.resolve_cached_file_path(&rel)? else {
                return Ok(None);
            };
            if !meta.file_type().is_file()
                || meta.len() == 0
                || meta.len() > MAX_DECODER_ALLOC_BYTES
            {
                tracing::warn!(
                    cache_key = %key,
                    size = meta.len(),
                    "ignoring empty, non-file, or oversized image cache entry"
                );
                return Ok(None);
            }

            let bytes = match fs::read(&path) {
                Ok(bytes) => bytes,
                Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(err) => return Err(TransformError::Io(err)),
            };

            // Reuse verified dimensions for immutable content-addressed BLAKE3 keys to skip
            // header parsing on repeat disk-cache hits.
            let cached_dims = this
                .disk_cache_dims
                .read()
                .ok()
                .and_then(|g| g.get(&key).copied());

            let (width, height) = if let Some(dims) = cached_dims {
                dims
            } else {
                let Some(dims) = imagesize::blob_size(&bytes).ok().and_then(|d| {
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
                if let Ok(mut guard) = this.disk_cache_dims.write() {
                    if guard.len() >= MAX_TRANSFORMER_DIMS_CACHE_ENTRIES {
                        guard.clear();
                    }
                    guard.insert(key.clone(), dims);
                }
                dims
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
        let canonical_cache_dir = Arc::clone(&self.canonical_cache_dir);
        let disk_cache_dims = Arc::clone(&self.disk_cache_dims);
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

            // Reject AVIF requests exceeding configured `media.max_avif_pixels` BEFORE allocating resize/encode buffers.
            let max_avif_pixels = config
                .max_avif_pixels
                .clamp(1, stoke_core::config::HARD_MAX_AVIF_PIXELS);
            if params_owned.fm == OutputFormat::Avif && out_area > max_avif_pixels {
                return Err(TransformError::AvifDimensionsExceeded {
                    width: geom.dst_width,
                    height: geom.dst_height,
                    max_pixels: max_avif_pixels,
                });
            }

            let resized = resize_color_correct(img, geom)?;
            let (out_w, out_h) = resized.dimensions();
            let encoded = encode_pixels_with_limits(
                &resized,
                params_owned.fm,
                params_owned.q,
                max_output_bytes,
                max_avif_pixels,
            )?;

            // Persist atomically to `{cache_dir}/{hash[0..2]}/{hash}.{ext}` via SafePath.
            // Regenerable derivative cache skips per-file `fsync` to avoid NVMe flush stalls.
            fs::create_dir_all(&cache_dir)?;
            let safe = SafePath::resolve(&cache_dir, &rel_cache)
                .map_err(|err| TransformError::Storage(err.to_string()))?;
            atomic_write_bytes_unsynced(safe.as_path(), &encoded)
                .map_err(|err| TransformError::Storage(err.to_string()))?;
            if let Some(fresh) = CachedCanonicalDir::from_dir(&cache_dir)
                && let Ok(mut guard) = canonical_cache_dir.write()
            {
                *guard = Some(fresh);
            }
            if let Ok(mut guard) = disk_cache_dims.write() {
                if guard.len() >= MAX_TRANSFORMER_DIMS_CACHE_ENTRIES {
                    guard.clear();
                }
                guard.insert(key_owned.clone(), (out_w, out_h));
            }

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

fn validate_crop_request_pre_decode(
    crop: &CropRequest,
    config: &MediaConfig,
    max_decode_pixels: u64,
) -> Result<(), TransformError> {
    if !crop.x.is_finite()
        || !crop.y.is_finite()
        || !crop.width.is_finite()
        || !crop.height.is_finite()
    {
        return Err(TransformError::InvalidParams(
            "crop rectangle coordinates must be finite numbers".to_owned(),
        ));
    }

    const BOUND_EPSILON: f64 = 1e-6;
    if crop.x < 0.0
        || crop.y < 0.0
        || crop.x > 1.0
        || crop.y > 1.0
        || crop.width <= 0.0
        || crop.height <= 0.0
        || crop.width > 1.0 + BOUND_EPSILON
        || crop.height > 1.0 + BOUND_EPSILON
        || crop.x + crop.width > 1.0 + BOUND_EPSILON
        || crop.y + crop.height > 1.0 + BOUND_EPSILON
    {
        return Err(TransformError::InvalidParams(
            "crop rectangle must lie strictly inside the image (0.0..=1.0)".to_owned(),
        ));
    }

    if crop.output_width == 0 || crop.output_height == 0 {
        return Err(TransformError::InvalidParams(
            "output width and height must be at least 1 pixel".to_owned(),
        ));
    }

    let effective_pixel_cap = max_decode_pixels.clamp(1, HARD_MAX_DECODE_PIXELS);
    let out_area = u64::from(crop.output_width).saturating_mul(u64::from(crop.output_height));
    if crop.output_width > config.max_width
        || crop.output_height > config.max_height
        || out_area > effective_pixel_cap
    {
        return Err(TransformError::InvalidParams(format!(
            "output dimensions {}x{} ({out_area} px) exceed configured limits ({}x{}, max {effective_pixel_cap} px)",
            crop.output_width, crop.output_height, config.max_width, config.max_height
        )));
    }

    Ok(())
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

    fn make_split_color_jpeg(width: u32, height: u32) -> Vec<u8> {
        let mut img = image::RgbImage::new(width, height);
        for (x, _y, px) in img.enumerate_pixels_mut() {
            *px = if x < width / 2 {
                image::Rgb([225, 25, 25])
            } else {
                image::Rgb([25, 35, 230])
            };
        }
        let mut out = Vec::new();
        let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 95);
        encoder.encode_image(&DynamicImage::ImageRgb8(img)).unwrap();
        out
    }

    /// Injects a standard TIFF/EXIF APP1 Orientation tag right after JPEG SOI (`FF D8`).
    fn inject_jpeg_exif_orientation(raw_jpeg: &[u8], orientation: u16) -> Vec<u8> {
        assert!(raw_jpeg.len() > 2 && raw_jpeg[0] == 0xFF && raw_jpeg[1] == 0xD8);
        let mut app1 = Vec::new();
        app1.extend_from_slice(&[0xFF, 0xE1]); // APP1 marker
        app1.extend_from_slice(&34u16.to_be_bytes()); // length including these 2 bytes
        app1.extend_from_slice(b"Exif\0\0");
        // Big-endian TIFF header ("MM", 42, IFD0 at offset 8)
        app1.extend_from_slice(b"MM");
        app1.extend_from_slice(&42u16.to_be_bytes());
        app1.extend_from_slice(&8u32.to_be_bytes());
        // IFD0: 1 entry -> Orientation (0x0112), SHORT (3), count 1, value in upper 2 bytes
        app1.extend_from_slice(&1u16.to_be_bytes());
        app1.extend_from_slice(&0x0112u16.to_be_bytes());
        app1.extend_from_slice(&3u16.to_be_bytes());
        app1.extend_from_slice(&1u32.to_be_bytes());
        app1.extend_from_slice(&orientation.to_be_bytes());
        app1.extend_from_slice(&0u16.to_be_bytes());
        // Next IFD offset = 0
        app1.extend_from_slice(&0u32.to_be_bytes());

        let mut out = Vec::with_capacity(raw_jpeg.len() + app1.len());
        out.extend_from_slice(&raw_jpeg[..2]);
        out.extend_from_slice(&app1);
        out.extend_from_slice(&raw_jpeg[2..]);
        out
    }

    fn make_rgba_webp(width: u32, height: u32) -> Vec<u8> {
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        for _y in 0..height {
            for x in 0..width {
                if x < width / 2 {
                    rgba.extend_from_slice(&[220, 40, 40, 255]);
                } else {
                    rgba.extend_from_slice(&[0, 0, 0, 0]);
                }
            }
        }
        let mut out = Vec::new();
        image_webp::WebPEncoder::new(&mut out)
            .encode(&rgba, width, height, image_webp::ColorType::Rgba8)
            .unwrap();
        out
    }

    #[test]
    fn project_focal_point_to_crop_maps_and_clamps_coordinates() {
        // Focal at center of crop [0.2, 0.8] x [0.1, 0.9] -> [0.5, 0.5]
        let centered = project_focal_point_to_crop([0.5, 0.5], 0.2, 0.1, 0.6, 0.8);
        assert!((centered[0] - 0.5).abs() < 1e-6);
        assert!((centered[1] - 0.5).abs() < 1e-6);

        // Focal at left quarter of crop [0.2, 0.6] -> (0.3 - 0.2) / 0.4 = 0.25
        let quarter = project_focal_point_to_crop([0.3, 0.75], 0.2, 0.5, 0.4, 0.5);
        assert!((quarter[0] - 0.25).abs() < 1e-6);
        assert!((quarter[1] - 0.5).abs() < 1e-6);

        // Focal outside crop clamps to [0.0, 1.0]
        let clamped = project_focal_point_to_crop([0.05, 0.99], 0.25, 0.1, 0.5, 0.5);
        assert_eq!(clamped, [0.0, 1.0]);
    }

    #[tokio::test]
    async fn crop_asset_extracts_exact_region_and_preserves_format_and_alpha() {
        let (_dir, media_service, transformer) = setup_transformer();

        // 1. Split-color PNG (200x100: left half red, right half blue)
        media_service
            .upload("crops/split.png", make_split_color_png(200, 100), Some("image/png"))
            .await
            .unwrap();

        let left = transformer
            .crop_asset(
                "crops/split.png",
                CropRequest {
                    x: 0.0,
                    y: 0.0,
                    width: 0.5,
                    height: 1.0,
                    output_width: 80,
                    output_height: 80,
                },
            )
            .await
            .unwrap();
        assert_eq!(left.format, OutputFormat::Png);
        assert_eq!((left.width, left.height), (80, 80));
        assert_eq!((left.source_width, left.source_height), (200, 100));
        let left_rgb = image::load_from_memory(&left.bytes).unwrap().into_rgb8();
        let px_left = left_rgb.get_pixel(40, 40);
        assert!(px_left[0] > 200 && px_left[2] < 50, "expected red left crop, got {px_left:?}");

        let right = transformer
            .crop_asset(
                "crops/split.png",
                CropRequest {
                    x: 0.5,
                    y: 0.0,
                    width: 0.5,
                    height: 1.0,
                    output_width: 100,
                    output_height: 100,
                },
            )
            .await
            .unwrap();
        let right_rgb = image::load_from_memory(&right.bytes).unwrap().into_rgb8();
        let px_right = right_rgb.get_pixel(50, 50);
        assert!(px_right[2] > 200 && px_right[0] < 50, "expected blue right crop, got {px_right:?}");

        // 2. Transparent PNG keeps alpha channel intact.
        media_service
            .upload("crops/alpha.png", make_rgba_png(80, 80), Some("image/png"))
            .await
            .unwrap();
        let alpha_png = transformer
            .crop_asset(
                "crops/alpha.png",
                CropRequest {
                    x: 0.0,
                    y: 0.0,
                    width: 1.0,
                    height: 1.0,
                    output_width: 40,
                    output_height: 40,
                },
            )
            .await
            .unwrap();
        assert_eq!(alpha_png.format, OutputFormat::Png);
        let decoded_png = image::load_from_memory(&alpha_png.bytes).unwrap().into_rgba8();
        assert_eq!(decoded_png.get_pixel(4, 20)[3], 255);
        assert_eq!(decoded_png.get_pixel(35, 20)[3], 0);

        // 3. Transparent WebP keeps format AND alpha channel intact.
        media_service
            .upload("crops/alpha.webp", make_rgba_webp(80, 80), Some("image/webp"))
            .await
            .unwrap();
        let alpha_webp = transformer
            .crop_asset(
                "crops/alpha.webp",
                CropRequest {
                    x: 0.0,
                    y: 0.0,
                    width: 1.0,
                    height: 1.0,
                    output_width: 40,
                    output_height: 40,
                },
            )
            .await
            .unwrap();
        assert_eq!(alpha_webp.format, OutputFormat::Webp);
        assert!(alpha_webp.bytes.starts_with(b"RIFF"));
        let decoded_webp = image::load_from_memory(&alpha_webp.bytes).unwrap().into_rgba8();
        assert_eq!(decoded_webp.get_pixel(4, 20)[3], 255);
        assert_eq!(decoded_webp.get_pixel(35, 20)[3], 0);

        // 4. JPEG keeps JPEG format.
        media_service
            .upload("crops/photo.jpg", make_split_color_jpeg(160, 100), Some("image/jpeg"))
            .await
            .unwrap();
        let jpg_crop = transformer
            .crop_asset(
                "crops/photo.jpg",
                CropRequest {
                    x: 0.0,
                    y: 0.0,
                    width: 0.5,
                    height: 1.0,
                    output_width: 80,
                    output_height: 100,
                },
            )
            .await
            .unwrap();
        assert_eq!(jpg_crop.format, OutputFormat::Jpeg);
        assert_eq!(&jpg_crop.bytes[..2], &[0xFF, 0xD8]);
    }

    #[tokio::test]
    async fn crop_asset_applies_exif_orientation_before_cropping() {
        let (_dir, media_service, transformer) = setup_transformer();

        // Raw 120x60 JPEG (left half red, right half blue) with EXIF Orientation=6 (Rotate90 CW).
        // Once rotated upright, image is 60x120 with TOP half red and BOTTOM half blue.
        let rotated_jpg = inject_jpeg_exif_orientation(&make_split_color_jpeg(120, 60), 6);

        // `inspect_oriented_raster_dimensions` must report raw (120, 60) and upright (60, 120).
        let (raw_dims, oriented_dims) = inspect_oriented_raster_dimensions(&rotated_jpg).unwrap();
        assert_eq!(raw_dims, (120, 60));
        assert_eq!(oriented_dims, (60, 120));

        // Uploading stores EXIF-oriented dimensions in the sidecar.
        let uploaded = media_service
            .upload("phone/rotated.jpg", rotated_jpg, Some("image/jpeg"))
            .await
            .unwrap();
        let meta = uploaded.meta.expect("sidecar meta");
        assert_eq!(meta.width, Some(60));
        assert_eq!(meta.height, Some(120));

        // Crop TOP half (y: 0..0.5) of oriented 60x120 -> 60x60 RED square.
        let top_crop = transformer
            .crop_asset(
                "phone/rotated.jpg",
                CropRequest {
                    x: 0.0,
                    y: 0.0,
                    width: 1.0,
                    height: 0.5,
                    output_width: 60,
                    output_height: 60,
                },
            )
            .await
            .unwrap();
        assert_eq!((top_crop.source_width, top_crop.source_height), (60, 120));
        assert_eq!((top_crop.width, top_crop.height), (60, 60));
        let top_rgb = image::load_from_memory(&top_crop.bytes).unwrap().into_rgb8();
        let px_top = top_rgb.get_pixel(30, 30);
        assert!(px_top[0] > 180 && px_top[2] < 70, "expected rotated top half red, got {px_top:?}");

        // Crop BOTTOM half (y: 0.5..1.0) -> 60x60 BLUE square.
        let bottom_crop = transformer
            .crop_asset(
                "phone/rotated.jpg",
                CropRequest {
                    x: 0.0,
                    y: 0.5,
                    width: 1.0,
                    height: 0.5,
                    output_width: 60,
                    output_height: 60,
                },
            )
            .await
            .unwrap();
        let bottom_rgb = image::load_from_memory(&bottom_crop.bytes).unwrap().into_rgb8();
        let px_bottom = bottom_rgb.get_pixel(30, 30);
        assert!(
            px_bottom[2] > 180 && px_bottom[0] < 70,
            "expected rotated bottom half blue, got {px_bottom:?}"
        );
    }

    #[tokio::test]
    async fn crop_asset_rejects_enlarging_bad_inputs_traversal_unsupported_and_busy() {
        let (_dir, media_service, transformer) = setup_transformer();
        media_service
            .upload("valid/photo.png", make_rgb_png(100, 80), Some("image/png"))
            .await
            .unwrap();

        // Never enlarge: exceeds source image dimensions.
        assert!(matches!(
            transformer
                .crop_asset(
                    "valid/photo.png",
                    CropRequest {
                        x: 0.0,
                        y: 0.0,
                        width: 1.0,
                        height: 1.0,
                        output_width: 120,
                        output_height: 80,
                    }
                )
                .await,
            Err(TransformError::InvalidParams(_))
        ));

        // Never enlarge: exceeds selected crop box dimensions (50x40 crop asked for 60x40).
        assert!(matches!(
            transformer
                .crop_asset(
                    "valid/photo.png",
                    CropRequest {
                        x: 0.0,
                        y: 0.0,
                        width: 0.5,
                        height: 0.5,
                        output_width: 60,
                        output_height: 40,
                    }
                )
                .await,
            Err(TransformError::InvalidParams(_))
        ));

        // Bad inputs: NaN, Infinity, negative coords, out-of-bounds, zero output, > max_width.
        for bad in [
            CropRequest { x: f64::NAN, y: 0.0, width: 0.5, height: 0.5, output_width: 20, output_height: 20 },
            CropRequest { x: 0.0, y: f64::INFINITY, width: 0.5, height: 0.5, output_width: 20, output_height: 20 },
            CropRequest { x: -0.1, y: 0.0, width: 0.5, height: 0.5, output_width: 20, output_height: 20 },
            CropRequest { x: 0.6, y: 0.0, width: 0.5, height: 0.5, output_width: 20, output_height: 20 },
            CropRequest { x: 0.0, y: 0.0, width: 0.0, height: 0.5, output_width: 20, output_height: 20 },
            CropRequest { x: 0.0, y: 0.0, width: 0.5, height: 0.5, output_width: 0, output_height: 20 },
            CropRequest { x: 0.0, y: 0.0, width: 1.0, height: 1.0, output_width: 5000, output_height: 80 },
        ] {
            assert!(
                matches!(
                    transformer.crop_asset("valid/photo.png", bad).await,
                    Err(TransformError::InvalidParams(_))
                ),
                "expected InvalidParams for {bad:?}"
            );
        }

        // Traversal and sidecar paths rejected.
        for bad_path in ["../escape.png", "valid/../escape.png", ".meta/photo.png.yaml"] {
            assert!(matches!(
                transformer
                    .crop_asset(
                        bad_path,
                        CropRequest {
                            x: 0.0,
                            y: 0.0,
                            width: 1.0,
                            height: 1.0,
                            output_width: 10,
                            output_height: 10,
                        }
                    )
                    .await,
                Err(TransformError::InvalidPath(_))
            ));
        }

        // Unsupported formats (GIF, SVG, PDF) rejected cleanly.
        let mut gif = Vec::new();
        gif.extend_from_slice(b"GIF89a");
        gif.extend_from_slice(&[1, 0, 1, 0, 0x80, 0, 0, 0, 0, 0, 255, 255, 255, 0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, 0x44, 1, 0, 0x3B]);
        media_service
            .disk()
            .put("valid/anim.gif", gif)
            .await
            .unwrap();
        assert!(matches!(
            transformer
                .crop_asset(
                    "valid/anim.gif",
                    CropRequest {
                        x: 0.0,
                        y: 0.0,
                        width: 1.0,
                        height: 1.0,
                        output_width: 1,
                        output_height: 1,
                    }
                )
                .await,
            Err(TransformError::UnsupportedSourceCodec(_))
        ));

        // Respects concurrency semaphore limit (`Busy`).
        let busy_transformer = transformer
            .with_permits(1, 1)
            .with_acquire_timeout(Duration::from_millis(40));
        let _held = Arc::clone(&busy_transformer.general_semaphore)
            .acquire_owned()
            .await
            .unwrap();
        assert!(matches!(
            busy_transformer
                .crop_asset(
                    "valid/photo.png",
                    CropRequest {
                        x: 0.0,
                        y: 0.0,
                        width: 1.0,
                        height: 1.0,
                        output_width: 40,
                        output_height: 40,
                    }
                )
                .await,
            Err(TransformError::Busy)
        ));
    }

    #[tokio::test]
    async fn asymmetric_limits_check_exif_oriented_dimensions_for_upload_and_crop() {
        let dir = TempDir::new().unwrap();
        let assets_dir = dir.path().join("assets");
        let cache_dir = dir.path().join("cache");
        let disk: Arc<dyn MediaDisk> = Arc::new(LocalMediaDisk::new(&assets_dir));
        let config = MediaConfig {
            max_width: 150,
            max_height: 80,
            ..MediaConfig::default()
        };
        let media_service = Arc::new(MediaService::new("public", disk, config.clone()));
        let transformer = ImageTransformer::new(Arc::clone(&media_service), cache_dir, config.clone());

        // Raw 60x120 JPEG with EXIF Orientation=6 (Rotate90 CW) -> oriented 120x60.
        // Fits asymmetric limits (150x80) even though raw height (120) exceeds max_height (80).
        let fits_oriented = inject_jpeg_exif_orientation(&make_split_color_jpeg(60, 120), 6);
        let uploaded = media_service
            .upload("asym/fits.jpg", fits_oriented, Some("image/jpeg"))
            .await
            .expect("oriented 120x60 should fit 150x80 limits");
        let meta = uploaded.meta.expect("sidecar meta");
        assert_eq!((meta.width, meta.height), (Some(120), Some(60)));

        let cropped = transformer
            .crop_asset(
                "asym/fits.jpg",
                CropRequest {
                    x: 0.0,
                    y: 0.0,
                    width: 0.5,
                    height: 1.0,
                    output_width: 60,
                    output_height: 60,
                },
            )
            .await
            .expect("crop on oriented 120x60 should succeed within 150x80 limits");
        assert_eq!((cropped.source_width, cropped.source_height), (120, 60));
        assert_eq!((cropped.width, cropped.height), (60, 60));

        // Raw 60x180 JPEG with EXIF Orientation=6 (Rotate90 CW) -> oriented 180x60.
        // Exceeds max_width (150) after EXIF rotation and must be rejected on upload & decode.
        let too_wide_oriented = inject_jpeg_exif_orientation(&make_split_color_jpeg(60, 180), 6);
        assert!(matches!(
            media_service
                .upload("asym/too-wide.jpg", too_wide_oriented.clone(), Some("image/jpeg"))
                .await,
            Err(MediaError::DimensionsExceeded {
                width: 180,
                height: 60,
                max_width: 150,
                max_height: 80,
            })
        ));
        assert!(matches!(
            decode_raster_safe(
                &too_wide_oriented,
                "asym/too-wide.jpg",
                &config,
                DEFAULT_MAX_DECODE_PIXELS
            ),
            Err(TransformError::DecompressionBomb(_))
        ));
    }

    #[tokio::test]
    async fn upload_new_unique_suffixes_collisions_atomically_without_overwriting() {
        let (_dir, media_service, _transformer) = setup_transformer();
        let first_bytes = make_rgb_png(32, 24);
        let second_bytes = make_split_color_png(32, 24);
        let third_bytes = make_rgba_png(32, 24);

        let (first, renamed_first) = media_service
            .upload_new_unique("crops", "harbor", "png", first_bytes.clone(), Some("image/png"))
            .await
            .unwrap();
        assert_eq!(first.path, "crops/harbor.png");
        assert!(!renamed_first);

        let (second, renamed_second) = media_service
            .upload_new_unique("crops", "harbor", "png", second_bytes, Some("image/png"))
            .await
            .unwrap();
        assert_eq!(second.path, "crops/harbor-2.png");
        assert!(renamed_second);

        let (third, renamed_third) = media_service
            .upload_new_unique("crops", "harbor", "png", third_bytes, Some("image/png"))
            .await
            .unwrap();
        assert_eq!(third.path, "crops/harbor-3.png");
        assert!(renamed_third);

        // Original file bytes remain intact.
        assert_eq!(
            media_service
                .disk()
                .get_bytes("crops/harbor.png", 1024 * 1024)
                .await
                .unwrap()
                .unwrap(),
            first_bytes
        );
    }

    #[tokio::test]
    async fn canonical_cache_dir_recovers_after_cache_directory_recreation() {
        let (_dir, media_service, transformer) = setup_transformer();
        let bytes = make_rgb_png(64, 48);
        media_service
            .upload_new_unique("recreate", "sample", "png", bytes, Some("image/png"))
            .await
            .unwrap();

        let params = TransformParams {
            w: Some(32),
            h: Some(24),
            fit: MediaFit::Cover,
            fm: OutputFormat::Webp,
            q: 80,
            focal: None,
        };
        let first = transformer
            .transform_custom("recreate/sample.png", params.clone())
            .await
            .unwrap();
        assert!(!first.cache_hit);

        let second = transformer
            .transform_custom("recreate/sample.png", params.clone())
            .await
            .unwrap();
        assert!(second.cache_hit);

        // Delete and recreate cache_dir while `transformer` is live; reads must not stay pinned
        // to the deleted inode.
        fs::remove_dir_all(&transformer.cache_dir).unwrap();
        fs::create_dir_all(&transformer.cache_dir).unwrap();

        let after_recreate = transformer
            .transform_custom("recreate/sample.png", params.clone())
            .await
            .unwrap();
        assert!(!after_recreate.cache_hit);

        let hit_after_rewrite = transformer
            .transform_custom("recreate/sample.png", params)
            .await
            .unwrap();
        assert!(hit_after_rewrite.cache_hit);
    }

    #[test]
    fn pre_crop_u8_pixels_preserves_adaptive_lanczos3_margin_on_high_ratio_downscale() {
        let src_w = 800u32;
        let src_h = 800u32;
        let mut raw = vec![0u8; (src_w * src_h * 3) as usize];
        // Bright stripe 10px outside the crop box tests that adaptive Lanczos3 margin (>4px on
        // 10x downscale) is kept inside the pre-cropped sub-buffer.
        for y in 0..src_h {
            for x in 0..src_w {
                let idx = ((y * src_w + x) * 3) as usize;
                raw[idx] = (x % 256) as u8;
                raw[idx + 1] = (y % 256) as u8;
                raw[idx + 2] = 128;
            }
        }
        let geom = ComputedGeometry {
            crop_box: CropBox {
                left: 200.0,
                top: 200.0,
                width: 300.0,
                height: 300.0,
            },
            dst_width: 30,
            dst_height: 30,
            is_upscale: false,
        };
        let (eff_w, eff_h, _cropped, eff_crop) = pre_crop_u8_pixels(raw, src_w, src_h, 3, geom);
        // 10x downscale with Lanczos3 (support=3.0) requires >= 30px margin on each side.
        assert!(eff_crop.left >= 30.0, "expected >=30px left margin, got {}", eff_crop.left);
        assert!(eff_crop.top >= 30.0, "expected >=30px top margin, got {}", eff_crop.top);
        assert!(
            f64::from(eff_w) - (eff_crop.left + eff_crop.width) >= 30.0,
            "expected >=30px right margin"
        );
        assert!(
            f64::from(eff_h) - (eff_crop.top + eff_crop.height) >= 30.0,
            "expected >=30px bottom margin"
        );
    }
}
