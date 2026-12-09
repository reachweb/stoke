//! Canonical image transform parameter parsing, HMAC-SHA256 URL signing, and constant-time
//! signature verification for Stoke CMS (`/img/{preset}/{*path}` and `/img/custom/{*path}`).

use std::fmt::{self, Write as _};
use std::str::FromStr;

use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use stoke_core::config::{MediaFit, MediaPreset};

use crate::transform::TransformError;

type HmacSha256 = Hmac<Sha256>;

/// Domain separation prefix included in every HMAC-SHA256 signing message.
const SIGNING_DOMAIN: &str = "stoke-img-v1";

/// Default encoder quality when omitted from query parameters.
pub const DEFAULT_TRANSFORM_QUALITY: u8 = 82;

/// Supported raster output formats for on-the-fly image transforms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputFormat {
    /// WebP (lossy VP8 for `q < 100`, lossless VP8L for `q == 100`).
    #[default]
    Webp,
    /// AVIF (pure-Rust `ravif` 8-bit AV1).
    Avif,
    /// Baseline JPEG (alpha flattened onto white `#FFFFFF`).
    Jpeg,
    /// Lossless PNG (`CompressionType::Fast` + adaptive filtering).
    Png,
}

impl OutputFormat {
    /// Returns the canonical lowercase query-parameter identifier (`"webp"`, `"avif"`, `"jpeg"`, `"png"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Webp => "webp",
            Self::Avif => "avif",
            Self::Jpeg => "jpeg",
            Self::Png => "png",
        }
    }

    /// Returns the canonical cache/file extension (`"webp"`, `"avif"`, `"jpg"`, `"png"`).
    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Webp => "webp",
            Self::Avif => "avif",
            Self::Jpeg => "jpg",
            Self::Png => "png",
        }
    }

    /// Returns the HTTP `Content-Type` MIME string for this output format.
    #[must_use]
    pub const fn mime_type(self) -> &'static str {
        match self {
            Self::Webp => "image/webp",
            Self::Avif => "image/avif",
            Self::Jpeg => "image/jpeg",
            Self::Png => "image/png",
        }
    }
}

impl fmt::Display for OutputFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for OutputFormat {
    type Err = TransformError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "webp" => Ok(Self::Webp),
            "avif" => Ok(Self::Avif),
            "jpeg" | "jpg" => Ok(Self::Jpeg),
            "png" => Ok(Self::Png),
            other => Err(TransformError::InvalidParams(format!(
                "unsupported output format `{other}` (expected webp, avif, jpeg, jpg, or png)"
            ))),
        }
    }
}

/// Validated image transform parameters for presets and signed custom URLs.
#[derive(Debug, Clone, PartialEq)]
pub struct TransformParams {
    /// Optional target width in pixels.
    pub w: Option<u32>,
    /// Optional target height in pixels.
    pub h: Option<u32>,
    /// Resize and crop fit strategy.
    pub fit: MediaFit,
    /// Target output format (default [`OutputFormat::Webp`]).
    pub fm: OutputFormat,
    /// Target encoder quality (`1..=100`, default `82`).
    pub q: u8,
    /// Optional normalized focal point `[x, y]` in `0.0..=1.0`.
    pub focal: Option<[f32; 2]>,
}

impl Default for TransformParams {
    fn default() -> Self {
        Self {
            w: None,
            h: None,
            fit: MediaFit::Cover,
            fm: OutputFormat::Webp,
            q: DEFAULT_TRANSFORM_QUALITY,
            focal: None,
        }
    }
}

impl TransformParams {
    /// Validates dimension bounds, quality range (`1..=100`), and optional focal point bounds.
    pub fn validate(&self, max_width: u32, max_height: u32) -> Result<(), TransformError> {
        if let Some(w) = self.w
            && (w == 0 || w > max_width)
        {
            return Err(TransformError::InvalidParams(format!(
                "width `{w}` must be within 1..={max_width}"
            )));
        }
        if let Some(h) = self.h
            && (h == 0 || h > max_height)
        {
            return Err(TransformError::InvalidParams(format!(
                "height `{h}` must be within 1..={max_height}"
            )));
        }
        if self.q == 0 || self.q > 100 {
            return Err(TransformError::InvalidParams(format!(
                "quality `{}` must be within 1..=100",
                self.q
            )));
        }
        if let Some(focal) = self.focal {
            validate_focal_coords(focal)?;
        }
        Ok(())
    }

    /// Serializes transform parameters into a deterministic, canonically ordered query string.
    ///
    /// Keys are always emitted in exact order: `w` (optional), `h` (optional), `fit`, `fm`, `q`,
    /// and `fp` (optional, formatted `{:.4},{:.4}`).
    #[must_use]
    pub fn canonical_query_string(&self) -> String {
        let mut out = String::with_capacity(64);
        if let Some(w) = self.w {
            let _ = write!(&mut out, "w={w}&");
        }
        if let Some(h) = self.h {
            let _ = write!(&mut out, "h={h}&");
        }
        let _ = write!(
            &mut out,
            "fit={}&fm={}&q={}",
            fit_as_str(self.fit),
            self.fm.as_str(),
            self.q
        );
        if let Some([fx, fy]) = self.focal {
            let nx = normalize_zero(fx);
            let ny = normalize_zero(fy);
            let _ = write!(&mut out, "&fp={nx:.4},{ny:.4}");
        }
        out
    }

    /// Builds validated [`TransformParams`] from a configured [`MediaPreset`] and optional focal point.
    pub fn from_preset(
        preset: &MediaPreset,
        focal: Option<[f32; 2]>,
    ) -> Result<Self, TransformError> {
        if preset.quality == 0 || preset.quality > 100 {
            return Err(TransformError::InvalidParams(format!(
                "preset quality `{}` must be within 1..=100",
                preset.quality
            )));
        }
        if preset.width == Some(0) {
            return Err(TransformError::InvalidParams(
                "preset width must be greater than 0".to_owned(),
            ));
        }
        if preset.height == Some(0) {
            return Err(TransformError::InvalidParams(
                "preset height must be greater than 0".to_owned(),
            ));
        }
        let fm = match preset.format.as_deref() {
            Some(raw) => OutputFormat::from_str(raw)?,
            None => OutputFormat::Webp,
        };
        if let Some(fp) = focal {
            validate_focal_coords(fp)?;
        }
        Ok(Self {
            w: preset.width,
            h: preset.height,
            fit: preset.fit,
            fm,
            q: preset.quality,
            focal,
        })
    }

    /// Parses and validates [`TransformParams`] along with an optional `s` HMAC signature from
    /// query key/value pairs.
    ///
    /// Supports `w`, `h`, `fit` (`cover`, `contain`, `scale` -> `Contain`, `crop`, `inside`),
    /// `fm` (`webp`, `avif`, `jpeg`, `jpg`, `png`), `q` (`1..=100`), `fp` (`x,y` in `0.0..=1.0`),
    /// and `s` (HMAC signature hex). Duplicate or unknown keys are rejected.
    pub fn from_query_pairs<'a>(
        pairs: impl IntoIterator<Item = (&'a str, &'a str)>,
        max_width: u32,
        max_height: u32,
    ) -> Result<(Self, Option<String>), TransformError> {
        let mut params = Self::default();
        let mut signature: Option<String> = None;

        let mut seen_w = false;
        let mut seen_h = false;
        let mut seen_fit = false;
        let mut seen_fm = false;
        let mut seen_q = false;
        let mut seen_fp = false;
        let mut seen_s = false;

        for (key, value) in pairs {
            match key {
                "w" => {
                    if seen_w {
                        return Err(TransformError::InvalidParams(
                            "duplicate query parameter `w`".to_owned(),
                        ));
                    }
                    seen_w = true;
                    let parsed = value.parse::<u32>().map_err(|_| {
                        TransformError::InvalidParams(format!("invalid width `{value}`"))
                    })?;
                    params.w = Some(parsed);
                }
                "h" => {
                    if seen_h {
                        return Err(TransformError::InvalidParams(
                            "duplicate query parameter `h`".to_owned(),
                        ));
                    }
                    seen_h = true;
                    let parsed = value.parse::<u32>().map_err(|_| {
                        TransformError::InvalidParams(format!("invalid height `{value}`"))
                    })?;
                    params.h = Some(parsed);
                }
                "fit" => {
                    if seen_fit {
                        return Err(TransformError::InvalidParams(
                            "duplicate query parameter `fit`".to_owned(),
                        ));
                    }
                    seen_fit = true;
                    params.fit = parse_fit(value)?;
                }
                "fm" => {
                    if seen_fm {
                        return Err(TransformError::InvalidParams(
                            "duplicate query parameter `fm`".to_owned(),
                        ));
                    }
                    seen_fm = true;
                    params.fm = OutputFormat::from_str(value)?;
                }
                "q" => {
                    if seen_q {
                        return Err(TransformError::InvalidParams(
                            "duplicate query parameter `q`".to_owned(),
                        ));
                    }
                    seen_q = true;
                    let parsed = value.parse::<u8>().map_err(|_| {
                        TransformError::InvalidParams(format!("invalid quality `{value}`"))
                    })?;
                    params.q = parsed;
                }
                "fp" => {
                    if seen_fp {
                        return Err(TransformError::InvalidParams(
                            "duplicate query parameter `fp`".to_owned(),
                        ));
                    }
                    seen_fp = true;
                    params.focal = Some(parse_focal_point(value)?);
                }
                "s" => {
                    if seen_s {
                        return Err(TransformError::InvalidParams(
                            "duplicate query parameter `s`".to_owned(),
                        ));
                    }
                    seen_s = true;
                    signature = Some(value.to_owned());
                }
                other => {
                    return Err(TransformError::InvalidParams(format!(
                        "unknown transform query parameter `{other}`"
                    )));
                }
            }
        }

        params.validate(max_width, max_height)?;
        Ok((params, signature))
    }
}

/// Computes the domain-separated HMAC-SHA256 signature (lowercase 64-char hex) for an image
/// transform request.
///
/// The canonical signed message is `"stoke-img-v1\n{normalized_path}\n{canonical_query}"`.
#[must_use]
pub fn sign_transform(app_key: &[u8], asset_path: &str, params: &TransformParams) -> String {
    let mut mac =
        HmacSha256::new_from_slice(app_key).expect("HMAC-SHA256 accepts keys of any length");
    let message = signing_message(asset_path, params);
    mac.update(message.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

/// Verifies an HMAC-SHA256 transform signature in constant time.
///
/// Strictly returns `false` if `app_key` is empty, `signature_hex` is not valid 64-character hex
/// (32 bytes), or the signature does not match.
#[must_use]
pub fn verify_transform(
    app_key: &[u8],
    asset_path: &str,
    params: &TransformParams,
    signature_hex: &str,
) -> bool {
    if app_key.is_empty() || signature_hex.len() != 64 {
        return false;
    }
    let Ok(provided) = hex::decode(signature_hex) else {
        return false;
    };
    if provided.len() != 32 {
        return false;
    }
    let Ok(mut mac) = HmacSha256::new_from_slice(app_key) else {
        return false;
    };
    let message = signing_message(asset_path, params);
    mac.update(message.as_bytes());
    mac.verify_slice(&provided).is_ok()
}

/// Builds a public URL for a named preset transform: `/img/{preset}/{normalized_path}`.
#[must_use]
pub fn preset_url(preset: &str, asset_path: &str) -> String {
    let encoded_preset = encode_url_segment(preset.trim().trim_matches('/'));
    let normalized = normalize_signing_path(asset_path);
    let encoded_path = encode_url_segments(&normalized);
    format!("/img/{encoded_preset}/{encoded_path}")
}

/// Builds an HMAC-signed custom transform URL:
/// `/img/custom/{normalized_path}?{canonical_query}&s={sig}`.
#[must_use]
pub fn signed_custom_url(app_key: &[u8], asset_path: &str, params: &TransformParams) -> String {
    let normalized = normalize_signing_path(asset_path);
    let encoded_path = encode_url_segments(&normalized);
    let canonical_query = params.canonical_query_string();
    let sig = sign_transform(app_key, &normalized, params);
    format!("/img/custom/{encoded_path}?{canonical_query}&s={sig}")
}

fn signing_message(asset_path: &str, params: &TransformParams) -> String {
    let normalized_path = normalize_signing_path(asset_path);
    let canonical_query = params.canonical_query_string();
    format!("{SIGNING_DOMAIN}\n{normalized_path}\n{canonical_query}")
}

pub(crate) fn normalize_signing_path(asset_path: &str) -> String {
    asset_path
        .trim_start_matches('/')
        .split('/')
        .filter(|seg| !seg.is_empty() && *seg != ".")
        .collect::<Vec<_>>()
        .join("/")
}

fn encode_url_segment(segment: &str) -> String {
    let mut encoded = String::with_capacity(segment.len());
    for &byte in segment.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(byte as char);
        } else {
            let _ = write!(&mut encoded, "%{byte:02X}");
        }
    }
    encoded
}

fn encode_url_segments(relative_path: &str) -> String {
    let mut encoded = String::with_capacity(relative_path.len());
    for (idx, segment) in relative_path.split('/').enumerate() {
        if idx > 0 {
            encoded.push('/');
        }
        encoded.push_str(&encode_url_segment(segment));
    }
    encoded
}

const fn fit_as_str(fit: MediaFit) -> &'static str {
    match fit {
        MediaFit::Cover => "cover",
        MediaFit::Contain => "contain",
        MediaFit::Crop => "crop",
        MediaFit::Inside => "inside",
    }
}

fn parse_fit(raw: &str) -> Result<MediaFit, TransformError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "cover" => Ok(MediaFit::Cover),
        "contain" | "scale" => Ok(MediaFit::Contain),
        "crop" => Ok(MediaFit::Crop),
        "inside" => Ok(MediaFit::Inside),
        other => Err(TransformError::InvalidParams(format!(
            "unsupported fit mode `{other}` (expected cover, contain, scale, crop, or inside)"
        ))),
    }
}

fn parse_focal_point(raw: &str) -> Result<[f32; 2], TransformError> {
    let Some((x_raw, y_raw)) = raw.split_once(',') else {
        return Err(TransformError::InvalidParams(format!(
            "invalid focal point `{raw}` (expected `x,y` in 0.0..=1.0)"
        )));
    };
    if y_raw.contains(',') {
        return Err(TransformError::InvalidParams(format!(
            "invalid focal point `{raw}` (expected exactly two coordinates `x,y`)"
        )));
    }
    let x = x_raw.parse::<f32>().map_err(|_| {
        TransformError::InvalidParams(format!("invalid focal point X coordinate `{x_raw}`"))
    })?;
    let y = y_raw.parse::<f32>().map_err(|_| {
        TransformError::InvalidParams(format!("invalid focal point Y coordinate `{y_raw}`"))
    })?;
    let focal = [x, y];
    validate_focal_coords(focal)?;
    Ok(focal)
}

fn validate_focal_coords(focal: [f32; 2]) -> Result<(), TransformError> {
    let [x, y] = focal;
    if !x.is_finite()
        || !y.is_finite()
        || !(0.0..=1.0).contains(&x)
        || !(0.0..=1.0).contains(&y)
    {
        return Err(TransformError::InvalidParams(format!(
            "invalid focal point [{x}, {y}]: coordinates must be finite and within 0.0..=1.0"
        )));
    }
    Ok(())
}

fn normalize_zero(v: f32) -> f32 {
    if v == 0.0 { 0.0 } else { v }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_format_parsing_and_metadata() {
        assert_eq!(OutputFormat::from_str("webp").unwrap(), OutputFormat::Webp);
        assert_eq!(OutputFormat::from_str("WEBP").unwrap(), OutputFormat::Webp);
        assert_eq!(OutputFormat::from_str("avif").unwrap(), OutputFormat::Avif);
        assert_eq!(OutputFormat::from_str("jpeg").unwrap(), OutputFormat::Jpeg);
        assert_eq!(OutputFormat::from_str("JPG").unwrap(), OutputFormat::Jpeg);
        assert_eq!(OutputFormat::from_str("png").unwrap(), OutputFormat::Png);
        assert!(OutputFormat::from_str("bmp").is_err());

        assert_eq!(OutputFormat::Webp.as_str(), "webp");
        assert_eq!(OutputFormat::Webp.extension(), "webp");
        assert_eq!(OutputFormat::Webp.mime_type(), "image/webp");

        assert_eq!(OutputFormat::Avif.as_str(), "avif");
        assert_eq!(OutputFormat::Avif.extension(), "avif");
        assert_eq!(OutputFormat::Avif.mime_type(), "image/avif");

        assert_eq!(OutputFormat::Jpeg.as_str(), "jpeg");
        assert_eq!(OutputFormat::Jpeg.extension(), "jpg");
        assert_eq!(OutputFormat::Jpeg.mime_type(), "image/jpeg");

        assert_eq!(OutputFormat::Png.as_str(), "png");
        assert_eq!(OutputFormat::Png.extension(), "png");
        assert_eq!(OutputFormat::Png.mime_type(), "image/png");
    }

    #[test]
    fn canonical_query_string_orders_keys_deterministically() {
        let params = TransformParams {
            w: Some(800),
            h: Some(600),
            fit: MediaFit::Cover,
            fm: OutputFormat::Webp,
            q: 82,
            focal: Some([-0.0, 0.75]),
        };
        assert_eq!(
            params.canonical_query_string(),
            "w=800&h=600&fit=cover&fm=webp&q=82&fp=0.0000,0.7500"
        );

        let no_dims = TransformParams {
            w: None,
            h: Some(400),
            fit: MediaFit::Inside,
            fm: OutputFormat::Avif,
            q: 70,
            focal: None,
        };
        assert_eq!(
            no_dims.canonical_query_string(),
            "h=400&fit=inside&fm=avif&q=70"
        );
    }

    #[test]
    fn from_query_pairs_maps_scale_and_validates_bounds() {
        let (params, sig) = TransformParams::from_query_pairs(
            [
                ("q", "75"),
                ("fm", "jpg"),
                ("fit", "scale"),
                ("h", "480"),
                ("w", "640"),
                ("fp", "0.25,0.8"),
                ("s", "deadbeef"),
            ],
            4096,
            4096,
        )
        .unwrap();

        assert_eq!(params.w, Some(640));
        assert_eq!(params.h, Some(480));
        assert_eq!(params.fit, MediaFit::Contain);
        assert_eq!(params.fm, OutputFormat::Jpeg);
        assert_eq!(params.q, 75);
        assert_eq!(params.focal, Some([0.25, 0.8]));
        assert_eq!(sig.as_deref(), Some("deadbeef"));

        // Bounds & invalid parameter rejections.
        assert!(TransformParams::from_query_pairs([("w", "0")], 4096, 4096).is_err());
        assert!(TransformParams::from_query_pairs([("w", "5000")], 4096, 4096).is_err());
        assert!(TransformParams::from_query_pairs([("h", "4097")], 4096, 4096).is_err());
        assert!(TransformParams::from_query_pairs([("q", "0")], 4096, 4096).is_err());
        assert!(TransformParams::from_query_pairs([("q", "101")], 4096, 4096).is_err());
        assert!(TransformParams::from_query_pairs([("fp", "1.2,0.5")], 4096, 4096).is_err());
        assert!(TransformParams::from_query_pairs([("fp", "NaN,0.5")], 4096, 4096).is_err());
        assert!(TransformParams::from_query_pairs([("fp", "0.5")], 4096, 4096).is_err());
        assert!(TransformParams::from_query_pairs([("fp", "0.1,0.2,0.3")], 4096, 4096).is_err());
        assert!(TransformParams::from_query_pairs([("fit", "stretch")], 4096, 4096).is_err());
        assert!(TransformParams::from_query_pairs([("w", "100"), ("w", "200")], 4096, 4096).is_err());
        assert!(TransformParams::from_query_pairs([("evil", "1")], 4096, 4096).is_err());
    }

    #[test]
    fn from_preset_builds_params_with_default_webp() {
        let preset = MediaPreset {
            width: Some(1200),
            height: Some(630),
            fit: MediaFit::Cover,
            quality: 85,
            format: None,
        };
        let params = TransformParams::from_preset(&preset, Some([0.3, 0.7])).unwrap();
        assert_eq!(params.w, Some(1200));
        assert_eq!(params.h, Some(630));
        assert_eq!(params.fit, MediaFit::Cover);
        assert_eq!(params.fm, OutputFormat::Webp);
        assert_eq!(params.q, 85);
        assert_eq!(params.focal, Some([0.3, 0.7]));

        let bad_preset = MediaPreset {
            quality: 0,
            ..preset
        };
        assert!(TransformParams::from_preset(&bad_preset, None).is_err());
    }

    #[test]
    fn hmac_signing_and_constant_time_verification() {
        let key = b"super-secret-stoke-app-key-32bytes!";
        let params = TransformParams {
            w: Some(640),
            h: Some(480),
            fit: MediaFit::Cover,
            fm: OutputFormat::Webp,
            q: 80,
            focal: Some([0.4, 0.6]),
        };

        let sig = sign_transform(key, "heroes/cover.jpg", &params);
        assert_eq!(sig.len(), 64);
        assert!(sig.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));

        assert!(verify_transform(key, "heroes/cover.jpg", &params, &sig));
        assert!(verify_transform(key, "/heroes/cover.jpg", &params, &sig));

        // Tampered parameters / path / key / hex must fail strictly.
        let mut tampered_w = params.clone();
        tampered_w.w = Some(641);
        assert!(!verify_transform(key, "heroes/cover.jpg", &tampered_w, &sig));
        assert!(!verify_transform(key, "heroes/other.jpg", &params, &sig));
        assert!(!verify_transform(b"wrong-key", "heroes/cover.jpg", &params, &sig));
        assert!(!verify_transform(b"", "heroes/cover.jpg", &params, &sig));
        assert!(!verify_transform(key, "heroes/cover.jpg", &params, ""));
        assert!(!verify_transform(key, "heroes/cover.jpg", &params, "zz".repeat(32).as_str()));
        assert!(!verify_transform(key, "heroes/cover.jpg", &params, &sig[..62]));
    }

    #[test]
    fn url_builders_round_trip_cleanly() {
        let key = b"url-builder-test-secret";
        assert_eq!(
            preset_url("hero", "/blog/2026/cover.jpg"),
            "/img/hero/blog/2026/cover.jpg"
        );
        assert_eq!(
            preset_url("/thumb/", "photos/my cover.png"),
            "/img/thumb/photos/my%20cover.png"
        );

        let params = TransformParams {
            w: Some(400),
            h: Some(300),
            fit: MediaFit::Contain,
            fm: OutputFormat::Avif,
            q: 72,
            focal: None,
        };
        let url = signed_custom_url(key, "blog/cover.jpg", &params);
        assert!(url.starts_with("/img/custom/blog/cover.jpg?w=400&h=300&fit=contain&fm=avif&q=72&s="));

        let query = url.split_once('?').unwrap().1;
        let pairs: Vec<(&str, &str)> = query
            .split('&')
            .map(|kv| kv.split_once('=').unwrap())
            .collect();
        let (parsed, sig) = TransformParams::from_query_pairs(pairs, 4096, 4096).unwrap();
        assert_eq!(parsed, params);
        assert!(verify_transform(key, "blog/cover.jpg", &parsed, sig.as_deref().unwrap()));
    }
}
