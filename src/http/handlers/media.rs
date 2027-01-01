//! On-the-fly responsive image transform HTTP handler (`T2.6`).
//!
//! Designed for stateless registration under `routing.routes(...)` at
//! `/img/{preset}/{*path}` (zero session, zero CSRF, zero Inertia overhead):
//! - Named presets (`/img/thumb/...`, `/img/card/...`, `/img/hero/...`, `/img/og/...`)
//! - Signed ad-hoc transforms (`/img/custom/...?...&s=<hmac-sha256-hex>`)

use std::sync::Arc;

use laravel::container::Inject;
use laravel::http::header::{
    CACHE_CONTROL, CONTENT_TYPE, ETAG, HeaderName, HeaderValue, RETRY_AFTER,
    X_CONTENT_TYPE_OPTIONS,
};
use laravel::http::{IntoResponse, Request, Response, StatusCode};
use stoke_media::{
    ImageTransformer, TransformError, TransformOutcome, TransformParams, verify_transform,
};

use crate::http::handlers::http_utils::if_none_match_matches;

const IMMUTABLE_CACHE_CONTROL: &str = "public, max-age=31536000, immutable";
const HEADER_IMAGE_CACHE: HeaderName = HeaderName::from_static("x-image-cache");

/// Shared service-container state for [`serve_image`].
#[derive(Debug, Clone)]
pub struct MediaTransformState {
    /// Image transformation & content-addressed cache service.
    pub transformer: Arc<ImageTransformer>,
    signing_key: Arc<[u8]>,
    /// Whether the active media disk has `visibility: public`. When `false` (`visibility: private`),
    /// unauthenticated `/img/*` endpoints fail closed with `404 Not Found` and `private, no-store`.
    is_public_disk: bool,
}

impl MediaTransformState {
    /// Creates a new [`MediaTransformState`] holding the image transformer and HMAC signing key
    /// (defaulting to public disk visibility for unit tests / standalone fixtures).
    #[must_use]
    pub fn new(transformer: Arc<ImageTransformer>, signing_key: impl AsRef<[u8]>) -> Self {
        Self::with_public_visibility(transformer, signing_key, true)
    }

    /// Creates a new [`MediaTransformState`] with explicit disk visibility enforcement.
    #[must_use]
    pub fn with_public_visibility(
        transformer: Arc<ImageTransformer>,
        signing_key: impl AsRef<[u8]>,
        is_public_disk: bool,
    ) -> Self {
        Self {
            transformer,
            signing_key: Arc::from(signing_key.as_ref()),
            is_public_disk,
        }
    }

    /// Returns whether the active media disk is configured with `visibility: public`.
    #[must_use]
    pub const fn is_public_disk(&self) -> bool {
        self.is_public_disk
    }

    /// Returns the raw HMAC-SHA256 signing key bytes.
    #[must_use]
    pub fn signing_key(&self) -> &[u8] {
        &self.signing_key
    }
}

/// Stateless Laravel Rust HTTP handler for `/img/{preset}/{*path}`.
///
/// - When `preset == "custom"`, parses and percent-decodes the query string and verifies the
///   HMAC-SHA256 signature (`s`) in constant time BEFORE touching disk or semaphores (`403` on
///   missing or invalid signature).
/// - Otherwise resolves the named preset via [`ImageTransformer::transform_preset`].
/// - Evaluates `If-None-Match` (exact or weak-normalized) for `304 Not Modified`.
/// - Sets immutable 1-year `Cache-Control`, strong `ETag`, `X-Content-Type-Options: nosniff`,
///   and `X-Image-Cache: HIT|MISS`.
pub async fn serve_image(
    laravel::routing::Params((preset, path)): laravel::routing::Params<(String, String)>,
    state: Inject<MediaTransformState>,
    request: Request,
) -> Response {
    // Fail closed when the active media disk has `visibility: private` so unauthenticated callers
    // cannot retrieve transformed derivatives of private assets, probe via `If-None-Match`, or
    // poison shared CDN caches.
    if !state.is_public_disk() {
        return error_response(StatusCode::NOT_FOUND, "asset not found");
    }

    let outcome = if preset == "custom" {
        let raw_query = request.uri().query().unwrap_or("");
        let decoded_pairs = match decode_query_pairs(raw_query) {
            Ok(pairs) => pairs,
            Err(msg) => return error_response(StatusCode::BAD_REQUEST, &msg),
        };

        // Missing signature must be rejected with 403 before touching disk or semaphores.
        let has_signature = decoded_pairs
            .iter()
            .any(|(k, v)| k == "s" && !v.is_empty());
        if !has_signature {
            return error_response(StatusCode::FORBIDDEN, "missing transform signature");
        }

        let pair_refs: Vec<(&str, &str)> = decoded_pairs
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let config = state.transformer.config();
        let (params, sig) = match TransformParams::from_query_pairs(
            pair_refs,
            config.max_width,
            config.max_height,
        ) {
            Ok(parsed) => parsed,
            Err(err) => return map_transform_error(err),
        };

        let Some(sig) = sig else {
            return error_response(StatusCode::FORBIDDEN, "missing transform signature");
        };

        if !verify_transform(state.signing_key(), &path, &params, &sig) {
            return error_response(StatusCode::FORBIDDEN, "invalid transform signature");
        }

        match state
            .transformer
            .transform_custom_conditional(&path, params, |etag| {
                if_none_match_matches(&request, etag)
            })
            .await
        {
            Ok(out) => out,
            Err(err) => return map_transform_error(err),
        }
    } else {
        match state
            .transformer
            .transform_preset_conditional(&preset, &path, |etag| {
                if_none_match_matches(&request, etag)
            })
            .await
        {
            Ok(out) => out,
            Err(err) => return map_transform_error(err),
        }
    };

    let transformed = match outcome {
        TransformOutcome::NotModified { etag, cache_hit } => {
            let clean_etag = etag.trim_matches('"');
            let quoted_etag = format!("\"{clean_etag}\"");
            let cache_status = if cache_hit { "HIT" } else { "MISS" };
            let mut resp = StatusCode::NOT_MODIFIED.into_response();
            let headers = resp.headers_mut();
            if let Ok(etag_hdr) = HeaderValue::from_str(&quoted_etag) {
                headers.insert(ETAG, etag_hdr);
            }
            headers.insert(
                CACHE_CONTROL,
                HeaderValue::from_static(IMMUTABLE_CACHE_CONTROL),
            );
            headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
            headers.insert(HEADER_IMAGE_CACHE, HeaderValue::from_static(cache_status));
            return resp;
        }
        TransformOutcome::Full(img) => img,
    };

    let clean_etag = transformed.etag.trim_matches('"');
    let quoted_etag = format!("\"{clean_etag}\"");
    let cache_status = if transformed.cache_hit { "HIT" } else { "MISS" };

    if if_none_match_matches(&request, clean_etag) {
        let mut resp = StatusCode::NOT_MODIFIED.into_response();
        let headers = resp.headers_mut();
        if let Ok(etag_hdr) = HeaderValue::from_str(&quoted_etag) {
            headers.insert(ETAG, etag_hdr);
        }
        headers.insert(
            CACHE_CONTROL,
            HeaderValue::from_static(IMMUTABLE_CACHE_CONTROL),
        );
        headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
        headers.insert(HEADER_IMAGE_CACHE, HeaderValue::from_static(cache_status));
        return resp;
    }

    let mut resp = (StatusCode::OK, transformed.bytes).into_response();
    let headers = resp.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static(transformed.content_type),
    );
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static(IMMUTABLE_CACHE_CONTROL),
    );
    if let Ok(etag_hdr) = HeaderValue::from_str(&quoted_etag) {
        headers.insert(ETAG, etag_hdr);
    }
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(HEADER_IMAGE_CACHE, HeaderValue::from_static(cache_status));
    resp
}

fn map_transform_error(err: TransformError) -> Response {
    match err {
        TransformError::UnknownPreset(preset) => {
            error_response(StatusCode::NOT_FOUND, &format!("unknown media preset `{preset}`"))
        }
        TransformError::AssetNotFound(_) => {
            error_response(StatusCode::NOT_FOUND, "asset not found")
        }
        TransformError::InvalidPath(_) => {
            error_response(StatusCode::BAD_REQUEST, "invalid asset path")
        }
        TransformError::InvalidParams(_) | TransformError::AvifDimensionsExceeded { .. } => {
            error_response(StatusCode::BAD_REQUEST, &err.to_string())
        }
        TransformError::DecompressionBomb(_) | TransformError::UnsupportedSourceCodec(_) => {
            error_response(StatusCode::UNPROCESSABLE_ENTITY, &err.to_string())
        }
        TransformError::DecodeFailed(_) => {
            error_response(StatusCode::UNPROCESSABLE_ENTITY, "failed to decode source image")
        }
        TransformError::Busy => {
            let mut resp = error_response(StatusCode::SERVICE_UNAVAILABLE, &err.to_string());
            resp.headers_mut()
                .insert(RETRY_AFTER, HeaderValue::from_static("2"));
            resp
        }
        TransformError::EncodeFailed(_) | TransformError::Storage(_) | TransformError::Io(_) => {
            tracing::error!(error = %err, "image transform pipeline internal failure");
            error_response(StatusCode::INTERNAL_SERVER_ERROR, "image transform failed")
        }
    }
}

fn error_response(status: StatusCode, message: &str) -> Response {
    let mut resp = (status, message.to_owned()).into_response();
    let headers = resp.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    resp
}

fn decode_query_pairs(raw_query: &str) -> Result<Vec<(String, String)>, String> {
    if raw_query.is_empty() {
        return Ok(Vec::new());
    }
    let mut pairs = Vec::new();
    for segment in raw_query.split('&') {
        if segment.is_empty() {
            continue;
        }
        let (raw_k, raw_v) = match segment.split_once('=') {
            Some((k, v)) => (k, v),
            None => (segment, ""),
        };
        let key = percent_decode_query(raw_k)?;
        let val = percent_decode_query(raw_v)?;
        pairs.push((key, val));
    }
    Ok(pairs)
}

fn percent_decode_query(input: &str) -> Result<String, String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' => {
                if i + 2 >= bytes.len() {
                    return Err("malformed percent-encoding in query string".to_owned());
                }
                let hi = hex_nibble(bytes[i + 1])
                    .ok_or_else(|| "invalid hex escape in query string".to_owned())?;
                let lo = hex_nibble(bytes[i + 2])
                    .ok_or_else(|| "invalid hex escape in query string".to_owned())?;
                out.push((hi << 4) | lo);
                i += 3;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| "query parameter is not valid UTF-8".to_owned())
}

const fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use laravel::Application;
    use laravel::testing::prelude::*;
    use stoke_core::config::{MediaConfig, MediaFit};
    use stoke_media::{
        LocalMediaDisk, MediaDisk, MediaService, OutputFormat, signed_custom_url,
    };
    use tempfile::TempDir;

    const TEST_SIGNING_KEY: &[u8] = b"stoke-test-signing-key-32-bytes!!";

    /// Minimal valid 64x48 PNG generated without needing `image` in root Cargo.toml.
    fn make_valid_png_bytes() -> Vec<u8> {
        // Use a valid 2x2 RGBA PNG (hand-crafted with valid zlib/CRC) — or let's build a valid
        // uncompressed DEFLATE zlib PNG cleanly in pure Rust!
        build_solid_png(64, 48, [40, 120, 210])
    }

    fn build_solid_png(width: u32, height: u32, rgb: [u8; 3]) -> Vec<u8> {
        let mut png = Vec::new();
        png.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);

        // IHDR: width, height, bit_depth=8, color_type=2 (RGB), compression=0, filter=0, interlace=0
        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        push_png_chunk(&mut png, b"IHDR", &ihdr);

        // Raw scanlines: 1 filter byte (0) + width * 3 bytes per row.
        let row_len = 1 + (width as usize) * 3;
        let mut row = Vec::with_capacity(row_len);
        row.push(0); // filter type None
        for _ in 0..width {
            row.extend_from_slice(&rgb);
        }
        let mut raw = Vec::with_capacity(row_len * (height as usize));
        for _ in 0..height {
            raw.extend_from_slice(&row);
        }

        // Wrap raw scanlines in valid stored-block zlib stream (RFC 1950 + RFC 1951).
        let mut zlib = Vec::new();
        zlib.push(0x78); // CMF: deflate, 32K window
        zlib.push(0x01); // FLG: no dict, check bits (0x7801 % 31 == 0)
        let mut offset = 0;
        while offset < raw.len() {
            let chunk_len = (raw.len() - offset).min(65_535);
            let is_final = offset + chunk_len == raw.len();
            zlib.push(u8::from(is_final)); // BFINAL | BTYPE=00 (stored)
            let len_u16 = chunk_len as u16;
            zlib.extend_from_slice(&len_u16.to_le_bytes());
            zlib.extend_from_slice(&(!len_u16).to_le_bytes());
            zlib.extend_from_slice(&raw[offset..offset + chunk_len]);
            offset += chunk_len;
        }
        let adler = adler32(&raw);
        zlib.extend_from_slice(&adler.to_be_bytes());

        push_png_chunk(&mut png, b"IDAT", &zlib);
        push_png_chunk(&mut png, b"IEND", &[]);
        png
    }

    fn push_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(chunk_type);
        out.extend_from_slice(data);
        let mut crc_input = Vec::with_capacity(4 + data.len());
        crc_input.extend_from_slice(chunk_type);
        crc_input.extend_from_slice(data);
        out.extend_from_slice(&crc32(&crc_input).to_be_bytes());
    }

    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc: u32 = 0xFFFF_FFFF;
        for &b in bytes {
            crc ^= u32::from(b);
            for _ in 0..8 {
                if crc & 1 != 0 {
                    crc = (crc >> 1) ^ 0xEDB8_8320;
                } else {
                    crc >>= 1;
                }
            }
        }
        !crc
    }

    fn adler32(bytes: &[u8]) -> u32 {
        const MOD_ADLER: u32 = 65_521;
        let mut a: u32 = 1;
        let mut b: u32 = 0;
        for &byte in bytes {
            a = (a + u32::from(byte)) % MOD_ADLER;
            b = (b + a) % MOD_ADLER;
        }
        (b << 16) | a
    }

    async fn build_test_app() -> (TempDir, Application) {
        let dir = TempDir::new().unwrap();
        let assets_dir = dir.path().join("assets");
        let cache_dir = dir.path().join("cache");
        let disk: Arc<dyn MediaDisk> = Arc::new(LocalMediaDisk::new(&assets_dir));
        let config = MediaConfig::default();
        let media_service = Arc::new(MediaService::new("public", disk, config.clone()));

        media_service
            .upload("heroes/cover.png", make_valid_png_bytes(), Some("image/png"))
            .await
            .unwrap();

        let transformer = Arc::new(ImageTransformer::new(media_service, cache_dir, config));
        let state = MediaTransformState::new(transformer, TEST_SIGNING_KEY);

        let app = Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_services(move |services| {
                services.instance(state);
            })
            .with_routing(|routing, _| {
                routing.routes(|route| {
                    route.get("/img/{preset}/{*path}", serve_image);
                });
            })
            .create();

        (dir, app)
    }

    #[tokio::test]
    async fn valid_preset_returns_200_immutable_then_cache_hit_and_304() {
        let (_dir, app) = build_test_app().await;

        // First request: cache MISS, 200 OK, WebP, immutable Cache-Control, strong ETag.
        let first = app.get("/img/thumb/heroes/cover.png").await;
        first.assert_ok();
        assert_eq!(first.header("content-type"), Some("image/webp"));
        assert_eq!(
            first.header("cache-control"),
            Some("public, max-age=31536000, immutable")
        );
        assert_eq!(first.header("x-content-type-options"), Some("nosniff"));
        assert_eq!(first.header("x-image-cache"), Some("MISS"));
        let etag = first
            .header("etag")
            .expect("response must include ETag")
            .to_owned();
        assert!(etag.starts_with('"') && etag.ends_with('"'));
        assert!(first.text().starts_with("RIFF"));
        assert!(first.text().contains("WEBP"));

        // Second request: cache HIT with identical ETag and body.
        let second = app.get("/img/thumb/heroes/cover.png").await;
        second.assert_ok();
        assert_eq!(second.header("x-image-cache"), Some("HIT"));
        assert_eq!(second.header("etag"), Some(etag.as_str()));
        assert_eq!(second.text(), first.text());

        // Third request with exact `If-None-Match`: 304 Not Modified.
        let not_modified = app
            .get("/img/thumb/heroes/cover.png")
            .header("if-none-match", &etag)
            .await;
        not_modified.assert_not_modified();
        assert_eq!(not_modified.header("etag"), Some(etag.as_str()));
        assert_eq!(
            not_modified.header("cache-control"),
            Some("public, max-age=31536000, immutable")
        );
        assert!(not_modified.text().is_empty());

        // Fourth request with weak `If-None-Match` (`W/"<etag>"`): also 304 Not Modified.
        let weak_etag = format!("W/{etag}");
        let weak_not_modified = app
            .get("/img/thumb/heroes/cover.png")
            .header("if-none-match", &weak_etag)
            .await;
        weak_not_modified.assert_not_modified();
    }

    #[tokio::test]
    async fn signed_custom_url_succeeds_while_unsigned_and_tampered_return_403() {
        let (dir, app) = build_test_app().await;

        let params = TransformParams {
            w: Some(40),
            h: Some(30),
            fit: MediaFit::Cover,
            fm: OutputFormat::Jpeg,
            q: 80,
            focal: Some([0.25, 0.75]),
        };
        let signed_url = signed_custom_url(TEST_SIGNING_KEY, "heroes/cover.png", &params);

        // Valid signed custom request returns 200 JPEG and writes content-addressed disk cache.
        let ok_resp = app.get(&signed_url).await;
        ok_resp.assert_ok();
        assert_eq!(ok_resp.header("content-type"), Some("image/jpeg"));
        assert_eq!(
            ok_resp.header("cache-control"),
            Some("public, max-age=31536000, immutable")
        );
        let etag_clean = ok_resp
            .header("etag")
            .expect("ETag header")
            .trim_matches('"');
        let cached_file = dir
            .path()
            .join("cache")
            .join(&etag_clean[..2])
            .join(format!("{etag_clean}.jpg"));
        let cached_bytes = std::fs::read(&cached_file).expect("cached JPEG on disk");
        assert!(cached_bytes.starts_with(&[0xFF, 0xD8, 0xFF]));

        // Percent-encoded comma in `fp=0.2500%2C0.7500` also decodes cleanly and hits cache.
        let encoded_fp_url = signed_url.replace("fp=0.2500,0.7500", "fp=0.2500%2C0.7500");
        let encoded_resp = app.get(&encoded_fp_url).await;
        encoded_resp.assert_ok();
        assert_eq!(encoded_resp.header("x-image-cache"), Some("HIT"));

        // Missing signature -> 403 Forbidden (even for non-existent path, proving pre-disk rejection).
        let missing_sig = app
            .get("/img/custom/does/not/exist.png?w=40&h=30&fit=cover&fm=jpeg&q=80")
            .await;
        missing_sig.assert_forbidden();

        // Tampered width with original signature -> 403 Forbidden.
        let tampered_width = signed_url.replace("w=40", "w=41");
        let forged_resp = app.get(&tampered_width).await;
        forged_resp.assert_forbidden();

        // Invalid hex signature -> 403 Forbidden.
        let bad_hex = "/img/custom/heroes/cover.png?w=40&h=30&fit=cover&fm=jpeg&q=80&s=notvalidhex";
        app.get(bad_hex).await.assert_forbidden();
    }

    #[tokio::test]
    async fn unknown_preset_missing_asset_and_error_status_mapping() {
        let (dir, app) = build_test_app().await;

        // Unknown preset -> 404 Not Found.
        app.get("/img/nonexistent/heroes/cover.png")
            .await
            .assert_not_found();

        // Missing asset -> 404 Not Found.
        app.get("/img/thumb/heroes/missing.png")
            .await
            .assert_not_found();

        // Signed AVIF exceeding 1920x1080 -> 400 Bad Request.
        let huge_avif = TransformParams {
            w: Some(2560),
            h: Some(1440),
            fit: MediaFit::Cover,
            fm: OutputFormat::Avif,
            q: 75,
            focal: None,
        };
        let huge_url = signed_custom_url(TEST_SIGNING_KEY, "heroes/cover.png", &huge_avif);
        app.get(&huge_url).await.assert_bad_request();

        // Non-rasterizable PDF on disk -> 422 Unprocessable Entity.
        std::fs::write(
            dir.path().join("assets").join("brochure.pdf"),
            b"%PDF-1.7\n1 0 obj\n<<>>\nendobj\n",
        )
        .unwrap();
        app.get("/img/thumb/brochure.pdf")
            .await
            .assert_unprocessable();

        // 503 Busy mapping sets Retry-After: 2.
        let busy_resp = map_transform_error(TransformError::Busy);
        assert_eq!(busy_resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            busy_resp.headers().get(RETRY_AFTER),
            Some(&HeaderValue::from_static("2"))
        );
    }

    #[tokio::test]
    async fn signed_media_url_resolver_urls_round_trip_through_serve_image_including_spaces() {
        use stoke_templates::{ImageTransformRequest, MediaUrlResolver};

        let dir = TempDir::new().unwrap();
        let asset_root = dir.path().join("assets");
        let cache_dir = dir.path().join("cache");
        let media_config = MediaConfig::default();

        let disk = Arc::new(LocalMediaDisk::new(&asset_root));
        let media_service = Arc::new(MediaService::new("public", disk, media_config.clone()));
        media_service
            .upload(
                "heroes/my cover photo.png",
                build_solid_png(120, 80, [40, 120, 200]),
                Some("image/png"),
            )
            .await
            .unwrap();

        let transformer = Arc::new(ImageTransformer::new(
            media_service,
            cache_dir,
            media_config.clone(),
        ));
        let handler_state = MediaTransformState::new(transformer, TEST_SIGNING_KEY);
        let resolver = crate::state::SignedMediaUrlResolver::new(
            &asset_root,
            Arc::new(media_config),
            Arc::from(TEST_SIGNING_KEY),
        );

        let app = Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_services(move |services| {
                services.instance(handler_state);
            })
            .with_routing(|routing, _| {
                routing.routes(|route| {
                    route.get("/img/{preset}/{*path}", serve_image);
                });
            })
            .create();

        let url = resolver.resolve_url(
            "/heroes/my cover photo.png",
            &ImageTransformRequest {
                preset: Some("hero".to_owned()),
                width: Some(64),
                format: Some("webp".to_owned()),
                ..ImageTransformRequest::default()
            },
        );
        assert!(url.contains("w=64&h=36&"), "expected scaled hero height 36: {url}");
        app.get(&url)
            .await
            .assert_ok()
            .assert_header("content-type", "image/webp")
            .assert_header("cache-control", IMMUTABLE_CACHE_CONTROL);
    }
}
