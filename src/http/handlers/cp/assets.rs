//! Control Panel Asset Manager, Visual Media Picker API & Focal Point Editor Handlers (`T4.10`).
//!
//! Endpoints (all mounted under `CpAuthenticate` + `RequirePermission` `assets.*` RBAC):
//! - `GET /cp/assets` — Inertia `Assets/Index` page OR JSON picker API (`Accept: application/json` / `?format=json`)
//! - `GET /cp/assets/file/{*path}` — Authenticated raw/download/SVG-sandboxed asset stream (`SafePath`, `nosniff`, CSP sandbox)
//! - `POST /cp/assets/upload` — Multipart upload enforcing `SafePath`, magic-byte MIME check, size & pixel-count caps,
//!   allowlist SVG sanitization, atomic write + `.meta/*.yaml` creation (compatible with `AesopEditor`)
//! - `POST /cp/assets/folders` — Safe folder creation under `storage.asset_root`
//! - `PUT /cp/assets/meta` — Atomically updates `.meta/*.yaml` (`alt`, `caption`, `credit`, `focal_point` clamped `0..=100`)
//! - `DELETE /cp/assets` — Computes backlinks across entries, terms, globals & navigations; blocks (`409 Conflict`)
//!   unless `force: true` is explicitly supplied

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::io::{self, Read as _, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, LazyLock, RwLock};

use chrono::{DateTime, Utc};
use futures_util::stream;
use laravel::auth::Authenticated;
use laravel::axum::body::{Body, Bytes};
use laravel::container::Inject;
use laravel::db;
use laravel::http::header::{
    ACCEPT_RANGES, CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE,
    CONTENT_SECURITY_POLICY, CONTENT_TYPE, ETAG, HeaderValue, RANGE, X_CONTENT_TYPE_OPTIONS,
};
use laravel::http::{IntoResponse, Method, Redirect, Request, Response, StatusCode, UploadedFile};
use laravel::inertia::props;
use laravel::routing::Params;
use laravel::session::Session;
use laravel::validation::{Field, Rule, RuleError, Rules, ValidRequest, ValidationRule};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use stoke_core::config::MediaFit;
use stoke_core::fs::SafePath;
use stoke_core::models::{Entry, NavNode};
use stoke_core::schema::{AesopNode, EntryStatus, FieldValue};
use stoke_core::store::ContentGraph;
use stoke_media::{
    AssetItem, AssetMetaUpdate, CropRequest, DEFAULT_FOCAL_POINT, HARD_MAX_DECODE_PIXELS,
    MediaError, OutputFormat, PRIVATE_RESERVED_DIR_NAME, SIDECAR_DIR_NAME, TransformError,
    TransformParams, find_asset_backlinks, is_reserved_private_path, mime_matches_allowlist,
    normalize_asset_rel_path, preset_url, project_focal_point_to_crop, signed_custom_url,
};
use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _};

use crate::ai::media::is_alt_text_raster_mime;
use crate::compat::inertia::{FieldError, render_cp, to_invalid_input};
use crate::compat::workflow::chrono_to_jiff;
use crate::http::errors::cp_json_error;
use crate::http::handlers::cp::entries::{
    json_no_store, load_user_roles, not_found_response, parse_query_map, read_json_payload,
    record_cp_audit, roles_allow_any, wants_json_api,
};
use crate::http::handlers::http_utils::if_none_match_matches;
use crate::models::{Role, User};
use crate::state::{AppState, AssetFileFingerprint};

const MAX_FOLDER_SCAN_DEPTH: usize = 16;
const MAX_FILENAME_CHARS: usize = 120;
const MAX_META_TEXT_CHARS: usize = 2_000;
/// Combined JSON byte cap for `transcript` + `transcriptSegments` so the rendered YAML
/// sidecar stays strictly under `stoke_media::MAX_SIDECAR_BYTES` (64 KiB) and 5,000 YAML nodes.
const MAX_META_TRANSCRIPT_BYTES: usize = 40 * 1024;
const MAX_META_TRANSCRIPT_SEGMENTS: usize = 500;

// ============================================================================
// DTOs (matching `resources/js/types/media.ts`)
// ============================================================================

/// Single content item referencing an asset (entries, terms, globals, or navigations).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetBacklinkDto {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub context_label: String,
    pub status: Option<String>,
    pub url: Option<String>,
}

/// Focal point percentage coordinates (`0.0..=100.0`) exposed to the Control Panel UI.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FocalPointPercentDto {
    pub x: f64,
    pub y: f64,
}

/// One diarized transcript segment stored on an audio asset's `.meta/*.yaml` sidecar.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetTranscriptSegmentDto {
    pub text: String,
    #[serde(default)]
    pub speaker: String,
    #[serde(alias = "start_seconds")]
    pub start_seconds: f64,
    #[serde(alias = "end_seconds")]
    pub end_seconds: f64,
}

/// Enriched media asset DTO for `Assets/Index.tsx`, `MediaPickerModal.tsx`, `AssetDetailsPanel.tsx`,
/// `FocalPointDialog.tsx`, `CropImageDialog.tsx`, and `AssetField.tsx`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetItemDto {
    pub path: String,
    pub filename: String,
    pub folder: String,
    pub disk: String,
    /// Primary display/insert URL (aspect-preserving signed WebP transform for raster images,
    /// or authenticated sandboxed URL for SVGs/other files).
    pub url: String,
    /// Fast thumbnail URL (`/img/thumb/...` for raster images, sandboxed URL for SVGs, `None` for non-images).
    pub thumb_url: Option<String>,
    /// High-resolution aspect-preserving preview URL for the Focal Point Editor & Details inspector.
    pub preview_url: Option<String>,
    /// Authenticated CP raw file download URL (`?download=1`).
    pub download_url: String,
    pub mime_type: String,
    pub category: String,
    pub is_image: bool,
    pub is_raster: bool,
    pub is_svg: bool,
    pub size: u64,
    pub size_label: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub dimensions: Option<String>,
    pub alt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alt_by_site: Option<indexmap::IndexMap<String, String>>,
    pub caption: Option<String>,
    pub credit: Option<String>,
    pub missing_alt: bool,
    pub focal_point: FocalPointPercentDto,
    pub focal_point_normalized: [f32; 2],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transcript: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transcript_segments: Option<Vec<AssetTranscriptSegmentDto>>,
    pub updated_at: Option<String>,
    pub updated_label: String,
    pub backlink_count: usize,
    pub backlinks: Vec<AssetBacklinkDto>,
}

/// Folder tree node for left-rail browsing in `Assets/Index.tsx` & `MediaPickerModal.tsx`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetFolderDto {
    pub path: String,
    pub name: String,
    pub depth: usize,
    pub direct_count: usize,
    pub total_count: usize,
    pub children: Vec<AssetFolderDto>,
}

/// Active query filters echoed back to `Assets/Index.tsx`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetFiltersDto {
    pub folder: String,
    pub q: String,
    pub mime: String,
    pub sort: String,
    pub select: Option<String>,
    pub recursive: bool,
}

/// User RBAC permissions for the Asset Manager UI.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetPermissionsDto {
    pub can_upload: bool,
    pub can_edit: bool,
    pub can_delete: bool,
    pub can_create_folder: bool,
}

/// Active media upload limits surfaced in the UI dropzone & progress panel.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetLimitsDto {
    pub max_upload_bytes: u64,
    pub max_upload_label: String,
    pub max_width: u32,
    pub max_height: u32,
    pub max_megapixels: f64,
    pub allowed_mime_types: Vec<String>,
}

/// Summary statistics for the Asset Manager header & filter tabs.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetSummaryDto {
    pub total_files: usize,
    pub folder_files: usize,
    pub total_bytes: u64,
    pub total_size_label: String,
    pub folder_bytes: u64,
    pub folder_size_label: String,
    pub missing_alt_count: usize,
    #[serde(rename = "missingRasterAltCount")]
    pub missing_raster_alt_count: usize,
    pub disk_root_label: String,
}

// ============================================================================
// Request Payloads
// ============================================================================

/// Validated multipart upload form (`POST /cp/assets/upload`).
#[laravel::input]
#[validate(authenticated)]
pub struct AssetUploadInput {
    #[validate(required)]
    pub file: UploadedFile,
    #[serde(default)]
    pub folder: Option<String>,
    #[serde(default)]
    pub alt: Option<String>,
    #[serde(default)]
    pub caption: Option<String>,
    #[serde(default)]
    pub credit: Option<String>,
    #[serde(default, alias = "replacePath")]
    pub replace_path: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum IncomingFocalPoint {
    Object { x: f64, y: f64 },
    Tuple([f64; 2]),
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateAssetMetaPayload {
    path: String,
    #[serde(default)]
    alt: Option<String>,
    #[serde(default, alias = "alt_by_site")]
    alt_by_site: Option<indexmap::IndexMap<String, String>>,
    #[serde(default)]
    site: Option<String>,
    #[serde(default)]
    caption: Option<String>,
    #[serde(default)]
    credit: Option<String>,
    #[serde(default, alias = "focal_point")]
    focal_point: Option<IncomingFocalPoint>,
    #[serde(default)]
    transcript: Option<String>,
    #[serde(default, alias = "transcript_segments")]
    transcript_segments: Option<Vec<AssetTranscriptSegmentDto>>,
}

/// Validated folder creation payload (`POST /cp/assets/folders`, Precognition-enabled).
#[laravel::input]
#[validate(authenticated, rules = Self::rules)]
pub struct CreateFolderInput {
    #[serde(default)]
    pub parent: Option<String>,
    #[validate(required)]
    pub name: String,
}

struct ValidFolderNameRule;

impl ValidationRule for ValidFolderNameRule {
    async fn validate(&self, field: &Field<'_>) -> Result<(), RuleError> {
        let raw = field.value.and_then(|v| v.as_str()).unwrap_or("");
        sanitize_folder_name(raw)
            .map(|_| ())
            .map_err(|msg| field.reject(msg))
    }
}

struct ValidFolderParentRule;

impl ValidationRule for ValidFolderParentRule {
    async fn validate(&self, field: &Field<'_>) -> Result<(), RuleError> {
        let raw = field.value.and_then(|v| v.as_str()).unwrap_or("");
        sanitize_folder_rel_path(raw)
            .map(|_| ())
            .map_err(|msg| field.reject(msg))
    }
}

impl CreateFolderInput {
    async fn rules(&self, _request: &Request, rules: Rules) -> laravel::Result<Rules> {
        Ok(rules
            .field("name", [Rule::custom(ValidFolderNameRule)])
            .field("parent", [Rule::custom(ValidFolderParentRule)]))
    }
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct DeleteAssetPayload {
    #[serde(default)]
    path: String,
    #[serde(default)]
    force: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CropRectPayload {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CropAssetPayload {
    path: String,
    crop: CropRectPayload,
    #[serde(alias = "output_width")]
    output_width: u32,
    #[serde(alias = "output_height")]
    output_height: u32,
    #[serde(alias = "file_name")]
    filename: String,
}

// ============================================================================
// Pure Helpers (Path Validation, Formatting, Focal Math, Backlink Scanning)
// ============================================================================

fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{} KB", (bytes + 512) / 1024)
    } else if bytes < 1024 * 1024 * 1024 {
        #[allow(clippy::cast_precision_loss)]
        let mb = bytes as f64 / (1024.0 * 1024.0);
        format!("{mb:.1} MB")
    } else {
        #[allow(clippy::cast_precision_loss)]
        let gb = bytes as f64 / (1024.0 * 1024.0 * 1024.0);
        format!("{gb:.2} GB")
    }
}

pub(crate) fn encode_url_path(relative_path: &str) -> String {
    let mut encoded = String::with_capacity(relative_path.len());
    for (idx, segment) in relative_path.split('/').enumerate() {
        if idx > 0 {
            encoded.push('/');
        }
        for &byte in segment.as_bytes() {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
                encoded.push(byte as char);
            } else {
                let _ = write!(&mut encoded, "%{byte:02X}");
            }
        }
    }
    encoded
}

fn normalized_mime_essence(raw_mime: &str) -> String {
    raw_mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

fn is_raster_transformable(mime: &str) -> bool {
    matches!(
        mime,
        "image/jpeg" | "image/png" | "image/webp" | "image/gif"
    )
}

fn is_image_mime(mime: &str) -> bool {
    mime.starts_with("image/")
}

fn asset_category_for_mime(mime: &str) -> &'static str {
    if mime.starts_with("image/") {
        "image"
    } else if mime.starts_with("video/") {
        "video"
    } else if mime.starts_with("audio/") {
        "audio"
    } else if mime == "application/pdf"
        || mime.starts_with("text/")
        || mime.contains("document")
        || mime.contains("spreadsheet")
        || mime.contains("presentation")
    {
        "document"
    } else {
        "other"
    }
}

pub(crate) fn guess_mime_from_filename(filename: &str) -> &'static str {
    match stoke_core::media::infer_mime_from_extension(Path::new(filename)) {
        Some("text/plain") => "text/plain; charset=utf-8",
        Some("text/csv") => "text/csv; charset=utf-8",
        Some(mime) => mime,
        None => "application/octet-stream",
    }
}

fn format_asset_timestamp(ts: Option<DateTime<Utc>>) -> String {
    match ts {
        Some(dt) => dt.format("%b %d, %H:%M").to_string(),
        None => "—".to_owned(),
    }
}

/// Validates and normalizes an optional relative folder path (returns `""` for root).
pub(crate) fn sanitize_folder_rel_path(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_matches('/');
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if trimmed.contains('\0')
        || trimmed.contains('\\')
        || trimmed.chars().any(char::is_control)
    {
        return Err("Folder path contains disallowed characters.".to_owned());
    }
    let mut parts = Vec::new();
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg
                    .to_str()
                    .ok_or_else(|| "Folder path must be valid UTF-8.".to_owned())?;
                if s.is_empty()
                    || s == SIDECAR_DIR_NAME
                    || s.eq_ignore_ascii_case(PRIVATE_RESERVED_DIR_NAME)
                    || s.starts_with('.')
                    || s.contains(':')
                {
                    return Err(format!("Invalid folder segment '{s}'."));
                }
                parts.push(s);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err("Folder path cannot contain traversal or root segments.".to_owned());
            }
        }
    }
    if parts.len() > MAX_FOLDER_SCAN_DEPTH {
        return Err(format!(
            "Folder path exceeds maximum nesting depth of {MAX_FOLDER_SCAN_DEPTH}."
        ));
    }
    Ok(parts.join("/"))
}

/// Validates a single newly created folder name (`[A-Za-z0-9_-]`, 1..=64 chars).
pub(crate) fn sanitize_folder_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err("Folder name must be between 1 and 64 characters.".to_owned());
    }
    if trimmed.starts_with('.')
        || trimmed == SIDECAR_DIR_NAME
        || trimmed.eq_ignore_ascii_case(PRIVATE_RESERVED_DIR_NAME)
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(
            "Folder name may only contain letters, numbers, hyphens, and underscores.".to_owned(),
        );
    }
    Ok(trimmed.to_ascii_lowercase())
}

/// Sanitizes an untrusted uploaded filename into a safe lowercase basename while preserving extension.
pub(crate) fn sanitize_upload_filename(raw: &str) -> Result<String, String> {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("").trim();
    if base.is_empty() || base == "." || base == ".." || base.contains('\0') {
        return Err("Uploaded filename is invalid.".to_owned());
    }

    let path = Path::new(base);
    let raw_stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .trim();
    let raw_ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();

    let mut stem = String::with_capacity(raw_stem.len().min(MAX_FILENAME_CHARS));
    let mut prev_dash = false;
    for ch in raw_stem.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() || lower == '_' {
            stem.push(lower);
            prev_dash = false;
        } else if (lower == '-' || lower.is_whitespace() || lower == '.') && !prev_dash && !stem.is_empty() {
            stem.push('-');
            prev_dash = true;
        }
        if stem.len() >= MAX_FILENAME_CHARS - 12 {
            break;
        }
    }
    let stem = stem.trim_matches(['-', '_', '.']);
    let clean_stem = if stem.is_empty() { "asset" } else { stem };

    let clean_ext: String = raw_ext
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(12)
        .collect();

    if clean_ext.is_empty() {
        Ok(clean_stem.to_owned())
    } else {
        Ok(format!("{clean_stem}.{clean_ext}"))
    }
}

/// Validates and sanitizes the user-supplied destination filename stem for `POST /cp/assets/crop`.
///
/// Rejects path separators, traversal segments, leading dots, null/control bytes, oversized names,
/// and stems with no letters or numbers. When `format` is `Some(...)`, strips a matching trailing
/// extension (e.g. `.jpg`/`.jpeg` for JPEG); when `None` (pre-decode validation), strips any
/// supported raster crop extension so invalid names fail before decoding pixels.
pub(crate) fn sanitize_crop_filename_stem(
    raw: &str,
    format: Option<OutputFormat>,
) -> Result<String, (StatusCode, &'static str, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_filename",
            "File name is required.".to_owned(),
        ));
    }
    if trimmed.len() > MAX_FILENAME_CHARS {
        return Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_filename",
            format!("File name cannot exceed {MAX_FILENAME_CHARS} characters."),
        ));
    }
    if trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
        || trimmed.contains('\0')
        || trimmed.chars().any(char::is_control)
        || trimmed.starts_with('.')
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "invalid_filename",
            "File name cannot contain path separators, traversal, or leading dots.".to_owned(),
        ));
    }

    let stripped = match format {
        Some(OutputFormat::Jpeg) => strip_ascii_suffix(trimmed, &[".jpg", ".jpeg"]),
        Some(OutputFormat::Png) => strip_ascii_suffix(trimmed, &[".png"]),
        Some(OutputFormat::Webp) => strip_ascii_suffix(trimmed, &[".webp"]),
        Some(OutputFormat::Avif) => trimmed,
        None => strip_ascii_suffix(trimmed, &[".jpg", ".jpeg", ".png", ".webp"]),
    };

    let mut stem = String::with_capacity(stripped.len().min(MAX_FILENAME_CHARS));
    let mut prev_dash = false;
    for ch in stripped.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() || lower == '_' {
            stem.push(lower);
            prev_dash = false;
        } else if (lower == '-' || lower.is_whitespace() || lower == '.')
            && !prev_dash
            && !stem.is_empty()
        {
            stem.push('-');
            prev_dash = true;
        }
        if stem.len() >= MAX_FILENAME_CHARS - 16 {
            break;
        }
    }
    let clean = stem.trim_matches(['-', '_', '.']);
    if clean.is_empty() {
        return Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_filename",
            "File name must contain letters or numbers.".to_owned(),
        ));
    }
    Ok(clean.to_owned())
}

fn strip_ascii_suffix<'a>(value: &'a str, suffixes: &[&str]) -> &'a str {
    for suffix in suffixes {
        if value.len() >= suffix.len() {
            let split_at = value.len() - suffix.len();
            if value.is_char_boundary(split_at)
                && value[split_at..].eq_ignore_ascii_case(suffix)
            {
                return &value[..split_at];
            }
        }
    }
    value
}

fn crop_extension_for_source(source_path: &str, format: OutputFormat) -> &'static str {
    if format == OutputFormat::Jpeg
        && Path::new(source_path)
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("jpeg"))
    {
        return "jpeg";
    }
    format.extension()
}

fn map_crop_transform_error(
    err: TransformError,
) -> laravel::Result<(StatusCode, String, &'static str)> {
    match err {
        TransformError::AssetNotFound(path) => Ok((
            StatusCode::NOT_FOUND,
            format!("Asset '{path}' was not found."),
            "not_found",
        )),
        TransformError::InvalidPath(_) => Ok((
            StatusCode::BAD_REQUEST,
            "Invalid asset path.".to_owned(),
            "invalid_path",
        )),
        TransformError::InvalidParams(msg) => Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            msg,
            "invalid_crop",
        )),
        TransformError::UnsupportedSourceCodec(msg) => Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            msg,
            "unsupported_crop_format",
        )),
        TransformError::DecompressionBomb(msg) | TransformError::DecodeFailed(msg) => Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            msg,
            "invalid_image",
        )),
        TransformError::Busy => Ok((
            StatusCode::SERVICE_UNAVAILABLE,
            "Image processing is busy; retry shortly.".to_owned(),
            "transform_busy",
        )),
        other => Err(io::Error::other(format!("image crop failed: {other}")).into()),
    }
}

/// Atomically stores a newly cropped image via [`stoke_media::MediaService::upload_new_unique`]
/// (zero-clone happy path, appending `-2`, `-3`, … under lock on collision).
async fn upload_unique_cropped_asset(
    state: &AppState,
    folder: &str,
    stem: &str,
    ext: &str,
    bytes: Vec<u8>,
    mime: &str,
) -> Result<(AssetItem, bool), MediaError> {
    state
        .media_service
        .upload_new_unique(folder, stem, ext, bytes, Some(mime))
        .await
}

/// Clamps incoming focal point percentage coordinates (`0..=100`) and converts to normalized `[f32; 2]` (`0.0..=1.0`).
pub(crate) fn clamp_focal_percent_to_normalized(x: f64, y: f64) -> Result<[f32; 2], String> {
    if !x.is_finite() || !y.is_finite() {
        return Err("Focal point coordinates must be finite numbers.".to_owned());
    }
    let cx = x.clamp(0.0, 100.0);
    let cy = y.clamp(0.0, 100.0);
    // Round to 4 decimal places normalized (0.01% precision) for clean deterministic YAML.
    let nx = ((cx / 100.0) * 10_000.0).round() / 10_000.0;
    let ny = ((cy / 100.0) * 10_000.0).round() / 10_000.0;
    #[allow(clippy::cast_possible_truncation)]
    Ok([nx as f32, ny as f32])
}

fn normalized_to_percent_dto(focal: [f32; 2]) -> FocalPointPercentDto {
    let x = (f64::from(focal[0]).clamp(0.0, 1.0) * 1000.0).round() / 10.0;
    let y = (f64::from(focal[1]).clamp(0.0, 1.0) * 1000.0).round() / 10.0;
    FocalPointPercentDto { x, y }
}

fn entry_title(entry: &Entry) -> String {
    for key in ["title", "name", "heading"] {
        if let Some(FieldValue::String(s)) = entry.data.get(key)
            && !s.trim().is_empty()
        {
            return s.clone();
        }
    }
    entry.slug.clone()
}

fn status_slug(status: EntryStatus) -> &'static str {
    match status {
        EntryStatus::Draft => "draft",
        EntryStatus::InReview => "in_review",
        EntryStatus::Scheduled => "scheduled",
        EntryStatus::Published => "published",
        EntryStatus::Archived => "archived",
    }
}

fn value_mentions_asset_path(val: &FieldValue, target_norm: &str) -> bool {
    match val {
        FieldValue::String(raw) => string_mentions_asset_path(raw, target_norm),
        FieldValue::List(items) => items
            .iter()
            .any(|item| value_mentions_asset_path(item, target_norm)),
        FieldValue::Map(map) => map
            .values()
            .any(|v| value_mentions_asset_path(v, target_norm)),
        FieldValue::Replicator(blocks) => blocks.iter().any(|b| {
            b.values
                .values()
                .any(|v| value_mentions_asset_path(v, target_norm))
        }),
        FieldValue::Aesop(nodes) => nodes.iter().any(|node| match node {
            AesopNode::Prose { node } => json_mentions_asset_path(node, target_norm),
            AesopNode::Set { values, .. } => values
                .values()
                .any(|v| value_mentions_asset_path(v, target_norm)),
        }),
        _ => false,
    }
}

fn json_mentions_asset_path(val: &Value, target_norm: &str) -> bool {
    match val {
        Value::String(s) => string_mentions_asset_path(s, target_norm),
        Value::Array(items) => items
            .iter()
            .any(|item| json_mentions_asset_path(item, target_norm)),
        Value::Object(map) => map
            .values()
            .any(|v| json_mentions_asset_path(v, target_norm)),
        _ => false,
    }
}

fn string_mentions_asset_path(raw: &str, target_norm: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let clean = trimmed.trim_start_matches('/');
    if clean == target_norm {
        return true;
    }
    let encoded_target = encode_url_path(target_norm);
    // Match `/img/<preset>/<path>`, `/img/custom/<path>?...`, `/assets/<path>`, or Markdown `](.../<path>)`.
    for needle in [
        format!("/{target_norm}"),
        format!("/{encoded_target}"),
    ] {
        if let Some(pos) = trimmed.find(&needle) {
            let after = &trimmed[pos + needle.len()..];
            if after.is_empty()
                || after.starts_with(['?', '#', ')', '"', '\'', ' ', '\t', '\r', '\n'])
            {
                return true;
            }
        }
    }
    false
}

fn nav_nodes_reference_asset(nodes: &[NavNode], target_norm: &str) -> bool {
    nodes.iter().any(|node| {
        node.url
            .as_deref()
            .is_some_and(|u| string_mentions_asset_path(u, target_norm))
            || node
                .data
                .values()
                .any(|v| value_mentions_asset_path(v, target_norm))
            || nav_nodes_reference_asset(&node.children, target_norm)
    })
}

/// Computes comprehensive asset backlinks across entries (Blueprint `asset` fields, `Aesop` prose
/// images, `body_markdown`, `Replicator`/`Group` blocks), taxonomy terms, globals, and navigations.
pub(crate) fn compute_asset_backlinks(
    graph: &ContentGraph,
    disk_name: &str,
    asset_path: &str,
    cp_prefix: &str,
) -> Vec<AssetBacklinkDto> {
    let target_norm = asset_path.trim().trim_start_matches('/');
    if target_norm.is_empty() {
        return Vec::new();
    }

    let mut seen: BTreeMap<String, AssetBacklinkDto> = BTreeMap::new();

    // 1. Canonical Blueprint-aware scan from `stoke-media` (entries, terms, globals).
    for raw_id in find_asset_backlinks(graph, disk_name, target_norm) {
        if let Some(rest) = raw_id.strip_prefix("global:") {
            if let Some((site, handle)) = rest.split_once(':') {
                let site_owned = site.to_owned();
                let handle_owned = handle.to_owned();
                let title = graph
                    .globals
                    .get(&(site_owned.clone(), handle_owned.clone()))
                    .and_then(|g| g.title.clone())
                    .unwrap_or_else(|| handle_owned.clone());
                seen.insert(
                    raw_id.clone(),
                    AssetBacklinkDto {
                        id: raw_id,
                        kind: "global".to_owned(),
                        title,
                        context_label: format!("Globals · {site_owned}"),
                        status: None,
                        url: Some(format!("{cp_prefix}/globals/{handle_owned}")),
                    },
                );
            }
        } else if let Some(entry) = graph.entries_by_id.get(&raw_id) {
            let col_title = graph
                .collections
                .get(&entry.collection)
                .map_or_else(|| entry.collection.clone(), |c| c.title.clone());
            seen.insert(
                format!("entry:{}", entry.id),
                AssetBacklinkDto {
                    id: entry.id.clone(),
                    kind: "entry".to_owned(),
                    title: entry_title(entry),
                    context_label: col_title,
                    status: Some(status_slug(entry.status).to_owned()),
                    url: Some(format!(
                        "{cp_prefix}/collections/{}/entries/{}",
                        entry.collection, entry.id
                    )),
                },
            );
        } else if let Some(term) = graph.terms_by_id.get(&raw_id) {
            let tax_title = graph
                .taxonomies
                .get(&term.taxonomy)
                .map_or_else(|| term.taxonomy.clone(), |t| t.title.clone());
            seen.insert(
                format!("term:{}", term.id),
                AssetBacklinkDto {
                    id: term.id.clone(),
                    kind: "term".to_owned(),
                    title: term.title.clone(),
                    context_label: tax_title,
                    status: None,
                    url: Some(format!("{cp_prefix}/taxonomies/{}", term.taxonomy)),
                },
            );
        }
    }

    // 2. Scan entry Aesop prose images, Markdown fields/body_markdown, and un-blueprinted entries.
    for entry in graph.entries_by_id.values() {
        let key = format!("entry:{}", entry.id);
        if seen.contains_key(&key) {
            continue;
        }
        let body_matches = entry
            .body_markdown
            .as_deref()
            .is_some_and(|md| string_mentions_asset_path(md, target_norm));
        let data_matches = entry
            .data
            .values()
            .any(|v| value_mentions_asset_path(v, target_norm));
        if body_matches || data_matches {
            let col_title = graph
                .collections
                .get(&entry.collection)
                .map_or_else(|| entry.collection.clone(), |c| c.title.clone());
            seen.insert(
                key,
                AssetBacklinkDto {
                    id: entry.id.clone(),
                    kind: "entry".to_owned(),
                    title: entry_title(entry),
                    context_label: col_title,
                    status: Some(status_slug(entry.status).to_owned()),
                    url: Some(format!(
                        "{cp_prefix}/collections/{}/entries/{}",
                        entry.collection, entry.id
                    )),
                },
            );
        }
    }

    // 3. Scan global sets (even if no blueprint registered or inside Aesop/Markdown strings).
    for ((site, handle), global) in &graph.globals {
        let key = format!("global:{site}:{handle}");
        if seen.contains_key(&key) {
            continue;
        }
        if global
            .data
            .values()
            .any(|v| value_mentions_asset_path(v, target_norm))
        {
            seen.insert(
                key.clone(),
                AssetBacklinkDto {
                    id: key,
                    kind: "global".to_owned(),
                    title: global.title.clone().unwrap_or_else(|| handle.clone()),
                    context_label: format!("Globals · {site}"),
                    status: None,
                    url: Some(format!("{cp_prefix}/globals/{handle}")),
                },
            );
        }
    }

    // 4. Scan navigation trees (`url` and custom node `data`).
    for ((site, handle), nav) in &graph.navigations {
        if nav_nodes_reference_asset(&nav.tree, target_norm) {
            let key = format!("nav:{site}:{handle}");
            seen.insert(
                key.clone(),
                AssetBacklinkDto {
                    id: key,
                    kind: "navigation".to_owned(),
                    title: nav.title.clone().unwrap_or_else(|| handle.clone()),
                    context_label: format!("Navigations · {site}"),
                    status: None,
                    url: Some(format!("{cp_prefix}/navigations/{handle}")),
                },
            );
        }
    }

    let mut out: Vec<AssetBacklinkDto> = seen.into_values().collect();
    out.sort_by(|a, b| a.title.cmp(&b.title).then_with(|| a.id.cmp(&b.id)));
    out
}

struct BatchAssetRefMatcher {
    /// Maps normalized asset paths and their URL-encoded variants to target index.
    needle_to_idx: HashMap<String, usize>,
    /// Distinct internal `/` counts across all needles so embedded `/...` URLs are matched in one
    /// pass per string without O(N × E) scans.
    slash_depths: Vec<usize>,
    target_count: usize,
}

impl BatchAssetRefMatcher {
    fn new(unique_targets: &[&str]) -> Self {
        let mut needle_to_idx = HashMap::with_capacity(unique_targets.len() * 2);
        let mut depths_set = std::collections::BTreeSet::new();

        for (idx, &target) in unique_targets.iter().enumerate() {
            if target.is_empty() {
                continue;
            }
            depths_set.insert(target.bytes().filter(|&b| b == b'/').count());
            needle_to_idx.entry(target.to_owned()).or_insert(idx);

            let encoded = encode_url_path(target);
            if encoded != target {
                depths_set.insert(encoded.bytes().filter(|&b| b == b'/').count());
                needle_to_idx.entry(encoded).or_insert(idx);
            }
        }

        Self {
            needle_to_idx,
            slash_depths: depths_set.into_iter().collect(),
            target_count: unique_targets.len(),
        }
    }

    fn scan_str(&self, raw: &str, matched: &mut std::collections::HashSet<usize>) {
        if matched.len() == self.target_count {
            return;
        }
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return;
        }

        // 1. Direct normalized path match (Blueprint `asset` fields, list items, or `./` paths).
        let clean = trimmed.trim_start_matches('/');
        if let Some(&idx) = self.needle_to_idx.get(clean) {
            matched.insert(idx);
        } else if (trimmed.contains("./") || trimmed.contains("//"))
            && let Ok(norm) = normalize_asset_rel_path(trimmed)
            && let Some(&idx) = self.needle_to_idx.get(&norm)
        {
            matched.insert(idx);
        }

        if matched.len() == self.target_count || !trimmed.contains('/') {
            return;
        }

        // 2. Single-pass scan for embedded `/<target>` and `/<encoded_target>` URLs (e.g.,
        //    `/img/<preset>/<path>`, `/assets/<path>`, or Markdown `](.../<path>)`).
        let bytes = trimmed.as_bytes();
        let mut slashes: Vec<usize> = Vec::new();
        for (pos, &b) in bytes.iter().enumerate() {
            if b == b'/' {
                slashes.push(pos);
            } else if matches!(
                b,
                b'?' | b'#' | b')' | b'"' | b'\'' | b' ' | b'\t' | b'\r' | b'\n'
            ) {
                self.match_at_terminator(trimmed, pos, &slashes, matched);
                if matched.len() == self.target_count {
                    return;
                }
            }
        }
        self.match_at_terminator(trimmed, trimmed.len(), &slashes, matched);
    }

    fn match_at_terminator(
        &self,
        trimmed: &str,
        end: usize,
        slashes: &[usize],
        matched: &mut std::collections::HashSet<usize>,
    ) {
        for &depth in &self.slash_depths {
            let needed = depth + 1;
            if slashes.len() < needed {
                continue;
            }
            let start_slash = slashes[slashes.len() - needed];
            if start_slash + 1 < end
                && let Some(&idx) = self.needle_to_idx.get(&trimmed[start_slash + 1..end])
            {
                matched.insert(idx);
            }
        }
    }

    fn scan_json(&self, val: &Value, matched: &mut std::collections::HashSet<usize>) {
        if matched.len() == self.target_count {
            return;
        }
        match val {
            Value::String(s) => self.scan_str(s, matched),
            Value::Array(items) => {
                for item in items {
                    self.scan_json(item, matched);
                    if matched.len() == self.target_count {
                        return;
                    }
                }
            }
            Value::Object(map) => {
                for v in map.values() {
                    self.scan_json(v, matched);
                    if matched.len() == self.target_count {
                        return;
                    }
                }
            }
            _ => {}
        }
    }

    fn scan_field_value(&self, val: &FieldValue, matched: &mut std::collections::HashSet<usize>) {
        if matched.len() == self.target_count {
            return;
        }
        match val {
            FieldValue::String(raw) => self.scan_str(raw, matched),
            FieldValue::List(items) => {
                for item in items {
                    self.scan_field_value(item, matched);
                    if matched.len() == self.target_count {
                        return;
                    }
                }
            }
            FieldValue::Map(map) => {
                for v in map.values() {
                    self.scan_field_value(v, matched);
                    if matched.len() == self.target_count {
                        return;
                    }
                }
            }
            FieldValue::Replicator(blocks) => {
                for block in blocks {
                    for v in block.values.values() {
                        self.scan_field_value(v, matched);
                        if matched.len() == self.target_count {
                            return;
                        }
                    }
                }
            }
            FieldValue::Aesop(nodes) => {
                for node in nodes {
                    match node {
                        AesopNode::Prose { node } => self.scan_json(node, matched),
                        AesopNode::Set { values, .. } => {
                            for v in values.values() {
                                self.scan_field_value(v, matched);
                                if matched.len() == self.target_count {
                                    return;
                                }
                            }
                        }
                    }
                    if matched.len() == self.target_count {
                        return;
                    }
                }
            }
            _ => {}
        }
    }

    fn scan_nav_nodes(&self, nodes: &[NavNode], matched: &mut std::collections::HashSet<usize>) {
        for node in nodes {
            if matched.len() == self.target_count {
                return;
            }
            if let Some(u) = node.url.as_deref() {
                self.scan_str(u, matched);
            }
            for v in node.data.values() {
                self.scan_field_value(v, matched);
                if matched.len() == self.target_count {
                    return;
                }
            }
            self.scan_nav_nodes(&node.children, matched);
        }
    }
}

/// Computes backlink counts for a batch of asset paths in a single pass over `graph`
/// (collecting referenced target paths once per entry/term/global/navigation instead of O(N × E)
/// repeated full-entry scans).
pub(crate) fn compute_asset_backlink_counts_for_paths(
    graph: &ContentGraph,
    _disk_name: &str,
    target_paths: &[String],
) -> HashMap<String, usize> {
    let mut counts: HashMap<String, usize> = HashMap::with_capacity(target_paths.len());
    if target_paths.is_empty() {
        return counts;
    }

    let mut unique_targets: Vec<&str> = Vec::with_capacity(target_paths.len());
    let mut seen_targets: std::collections::HashSet<&str> =
        std::collections::HashSet::with_capacity(target_paths.len());
    for p in target_paths {
        let trimmed = p.trim().trim_start_matches('/');
        if !trimmed.is_empty() && seen_targets.insert(trimmed) {
            unique_targets.push(trimmed);
        }
    }
    if unique_targets.is_empty() {
        return counts;
    }

    let matcher = BatchAssetRefMatcher::new(&unique_targets);
    let mut doc_counts: Vec<usize> = vec![0; unique_targets.len()];
    let mut matched: std::collections::HashSet<usize> =
        std::collections::HashSet::with_capacity(unique_targets.len().min(16));

    for entry in graph.entries_by_id.values() {
        matched.clear();
        if let Some(md) = entry.body_markdown.as_deref() {
            matcher.scan_str(md, &mut matched);
        }
        for v in entry.data.values() {
            matcher.scan_field_value(v, &mut matched);
            if matched.len() == matcher.target_count {
                break;
            }
        }
        for &idx in &matched {
            doc_counts[idx] += 1;
        }
    }

    for term in graph.terms_by_id.values() {
        matched.clear();
        for v in term.data.values() {
            matcher.scan_field_value(v, &mut matched);
            if matched.len() == matcher.target_count {
                break;
            }
        }
        for &idx in &matched {
            doc_counts[idx] += 1;
        }
    }

    for global in graph.globals.values() {
        matched.clear();
        for v in global.data.values() {
            matcher.scan_field_value(v, &mut matched);
            if matched.len() == matcher.target_count {
                break;
            }
        }
        for &idx in &matched {
            doc_counts[idx] += 1;
        }
    }

    for nav in graph.navigations.values() {
        matched.clear();
        matcher.scan_nav_nodes(&nav.tree, &mut matched);
        for &idx in &matched {
            doc_counts[idx] += 1;
        }
    }

    for (idx, path) in unique_targets.into_iter().enumerate() {
        counts.insert(path.to_owned(), doc_counts[idx]);
    }
    counts
}

/// Maximum number of inline backlink DTOs serialized per asset in list views (`GET /cp/assets`
/// and editor asset hydration). `backlink_count` always reflects the exact total reference count,
/// and `DELETE /cp/assets` always computes the complete uncapped backlink list.
const MAX_INLINE_ASSET_BACKLINKS: usize = 25;

type AssetBacklinkBatchResult = HashMap<String, (usize, Vec<AssetBacklinkDto>)>;
type AssetBacklinkBatchCacheKey = (u64, u64, String, [u8; 32]);

static ASSET_BACKLINK_BATCH_CACHE: LazyLock<
    RwLock<HashMap<AssetBacklinkBatchCacheKey, Arc<AssetBacklinkBatchResult>>>,
> = LazyLock::new(|| RwLock::new(HashMap::new()));

/// Computes exact backlink counts and up to `max_inline_per_asset` sorted [`AssetBacklinkDto`]s
/// for a batch of asset paths in a SINGLE pass over `graph` (fixing O(N_assets × N_entries)),
/// caching the result per `(graph.instance_id(), graph.generation, cp_prefix, target_set_hash)`.
pub(crate) fn compute_asset_backlinks_batch(
    graph: &ContentGraph,
    target_paths: &[String],
    cp_prefix: &str,
    max_inline_per_asset: usize,
) -> Arc<AssetBacklinkBatchResult> {
    if target_paths.is_empty() {
        return Arc::new(HashMap::new());
    }

    let mut unique_targets: Vec<&str> = Vec::with_capacity(target_paths.len());
    let mut seen_targets: std::collections::HashSet<&str> =
        std::collections::HashSet::with_capacity(target_paths.len());
    for p in target_paths {
        let trimmed = p.trim().trim_start_matches('/');
        if !trimmed.is_empty() && seen_targets.insert(trimmed) {
            unique_targets.push(trimmed);
        }
    }
    if unique_targets.is_empty() {
        return Arc::new(HashMap::new());
    }

    let mut sorted_for_hash = unique_targets.clone();
    sorted_for_hash.sort_unstable();
    let mut hasher = blake3::Hasher::new();
    for t in &sorted_for_hash {
        hasher.update(t.as_bytes());
        hasher.update(&[0]);
    }
    hasher.update(&max_inline_per_asset.to_le_bytes());
    let target_hash: [u8; 32] = *hasher.finalize().as_bytes();
    let cache_key = (
        graph.instance_id(),
        graph.generation,
        cp_prefix.to_owned(),
        target_hash,
    );

    if let Ok(guard) = ASSET_BACKLINK_BATCH_CACHE.read()
        && let Some(hit) = guard.get(&cache_key)
    {
        return Arc::clone(hit);
    }

    let matcher = BatchAssetRefMatcher::new(&unique_targets);
    let mut per_target_counts: Vec<usize> = vec![0; unique_targets.len()];
    let mut per_target_dtos: Vec<Vec<AssetBacklinkDto>> =
        (0..unique_targets.len()).map(|_| Vec::new()).collect();
    let mut matched: std::collections::HashSet<usize> =
        std::collections::HashSet::with_capacity(unique_targets.len().min(16));

    // Scan entries in deterministic title/id order so capped lists are deterministic without
    // allocating DTOs for thousands of entries beyond the inline cap.
    let mut entry_list: Vec<&Arc<Entry>> = graph.entries_by_id.values().collect();
    entry_list.sort_by(|a, b| a.id.cmp(&b.id));
    for entry in entry_list {
        matched.clear();
        if let Some(md) = entry.body_markdown.as_deref() {
            matcher.scan_str(md, &mut matched);
        }
        for v in entry.data.values() {
            matcher.scan_field_value(v, &mut matched);
            if matched.len() == matcher.target_count {
                break;
            }
        }
        if matched.is_empty() {
            continue;
        }
        let mut dto_opt: Option<AssetBacklinkDto> = None;
        for &idx in &matched {
            per_target_counts[idx] += 1;
            if per_target_dtos[idx].len() < max_inline_per_asset {
                let dto = dto_opt.get_or_insert_with(|| {
                    let col_title = graph
                        .collections
                        .get(&entry.collection)
                        .map_or_else(|| entry.collection.clone(), |c| c.title.clone());
                    AssetBacklinkDto {
                        id: entry.id.clone(),
                        kind: "entry".to_owned(),
                        title: entry_title(entry),
                        context_label: col_title,
                        status: Some(status_slug(entry.status).to_owned()),
                        url: Some(format!(
                            "{cp_prefix}/collections/{}/entries/{}",
                            entry.collection, entry.id
                        )),
                    }
                });
                per_target_dtos[idx].push(dto.clone());
            }
        }
    }

    for term in graph.terms_by_id.values() {
        matched.clear();
        for v in term.data.values() {
            matcher.scan_field_value(v, &mut matched);
            if matched.len() == matcher.target_count {
                break;
            }
        }
        if matched.is_empty() {
            continue;
        }
        let mut dto_opt: Option<AssetBacklinkDto> = None;
        for &idx in &matched {
            per_target_counts[idx] += 1;
            if per_target_dtos[idx].len() < max_inline_per_asset {
                let dto = dto_opt.get_or_insert_with(|| {
                    let tax_title = graph
                        .taxonomies
                        .get(&term.taxonomy)
                        .map_or_else(|| term.taxonomy.clone(), |t| t.title.clone());
                    AssetBacklinkDto {
                        id: term.id.clone(),
                        kind: "term".to_owned(),
                        title: term.title.clone(),
                        context_label: tax_title,
                        status: None,
                        url: Some(format!("{cp_prefix}/taxonomies/{}", term.taxonomy)),
                    }
                });
                per_target_dtos[idx].push(dto.clone());
            }
        }
    }

    for ((site, handle), global) in &graph.globals {
        matched.clear();
        for v in global.data.values() {
            matcher.scan_field_value(v, &mut matched);
            if matched.len() == matcher.target_count {
                break;
            }
        }
        if matched.is_empty() {
            continue;
        }
        let mut dto_opt: Option<AssetBacklinkDto> = None;
        for &idx in &matched {
            per_target_counts[idx] += 1;
            if per_target_dtos[idx].len() < max_inline_per_asset {
                let dto = dto_opt.get_or_insert_with(|| {
                    let key = format!("global:{site}:{handle}");
                    AssetBacklinkDto {
                        id: key,
                        kind: "global".to_owned(),
                        title: global.title.clone().unwrap_or_else(|| handle.clone()),
                        context_label: format!("Globals · {site}"),
                        status: None,
                        url: Some(format!("{cp_prefix}/globals/{handle}")),
                    }
                });
                per_target_dtos[idx].push(dto.clone());
            }
        }
    }

    for ((site, handle), nav) in &graph.navigations {
        matched.clear();
        matcher.scan_nav_nodes(&nav.tree, &mut matched);
        if matched.is_empty() {
            continue;
        }
        let mut dto_opt: Option<AssetBacklinkDto> = None;
        for &idx in &matched {
            per_target_counts[idx] += 1;
            if per_target_dtos[idx].len() < max_inline_per_asset {
                let dto = dto_opt.get_or_insert_with(|| {
                    let key = format!("nav:{site}:{handle}");
                    AssetBacklinkDto {
                        id: key,
                        kind: "navigation".to_owned(),
                        title: nav.title.clone().unwrap_or_else(|| handle.clone()),
                        context_label: format!("Navigations · {site}"),
                        status: None,
                        url: Some(format!("{cp_prefix}/navigations/{handle}")),
                    }
                });
                per_target_dtos[idx].push(dto.clone());
            }
        }
    }

    let mut out: AssetBacklinkBatchResult = HashMap::with_capacity(unique_targets.len());
    for (idx, path) in unique_targets.into_iter().enumerate() {
        let mut dtos = std::mem::take(&mut per_target_dtos[idx]);
        dtos.sort_by(|a, b| a.title.cmp(&b.title).then_with(|| a.id.cmp(&b.id)));
        out.insert(path.to_owned(), (per_target_counts[idx], dtos));
    }

    let result = Arc::new(out);
    if let Ok(mut guard) = ASSET_BACKLINK_BATCH_CACHE.write() {
        if guard.len() >= 32 {
            guard.clear();
        }
        guard.insert(cache_key, Arc::clone(&result));
    }
    result
}

/// Converts a `stoke_media::AssetItem` into a Control Panel [`AssetItemDto`].
pub(crate) fn build_asset_dto(
    state: &AppState,
    graph: &ContentGraph,
    item: &AssetItem,
    cp_prefix: &str,
) -> AssetItemDto {
    let backlinks = compute_asset_backlinks(graph, &item.disk, &item.path, cp_prefix);
    let count = backlinks.len();
    build_asset_dto_with_backlinks(state, graph, item, cp_prefix, count, backlinks)
}

fn build_asset_dto_with_backlinks(
    state: &AppState,
    graph: &ContentGraph,
    item: &AssetItem,
    cp_prefix: &str,
    backlink_count: usize,
    backlinks: Vec<AssetBacklinkDto>,
) -> AssetItemDto {
    let filename = item
        .path
        .rsplit('/')
        .next()
        .unwrap_or(&item.path)
        .to_owned();
    let folder = item
        .path
        .rsplit_once('/')
        .map_or_else(String::new, |(parent, _)| parent.to_owned());

    let mime_type = item
        .meta
        .as_ref()
        .map(|m| m.mime.clone())
        .unwrap_or_else(|| guess_mime_from_filename(&filename).to_owned());
    let category = asset_category_for_mime(&mime_type).to_owned();
    let is_image = is_image_mime(&mime_type);
    let is_svg = mime_type == "image/svg+xml";
    let is_raster = is_raster_transformable(&mime_type);

    let encoded_rel = encode_url_path(&item.path);
    let raw_cp_url = format!("{cp_prefix}/assets/file/{encoded_rel}");
    let download_url = format!("{raw_cp_url}?download=1");

    let public_img_available = state.media_transform_state.is_public_disk();

    let thumb_url = if is_raster && public_img_available {
        Some(preset_url("thumb", &item.path))
    } else if is_image {
        Some(raw_cp_url.clone())
    } else {
        None
    };

    let preview_url = if is_raster && public_img_available {
        Some(signed_custom_url(
            state.signing_key(),
            &item.path,
            &TransformParams {
                w: Some(1200),
                h: None,
                fit: MediaFit::Inside,
                fm: OutputFormat::Webp,
                q: 85,
                focal: None,
            },
        ))
    } else if is_image {
        Some(raw_cp_url.clone())
    } else {
        None
    };

    // Primary insert URL for AesopEditor & public templates: aspect-preserving signed WebP for
    // raster images (works on public Zero-JS routes without CP auth); raw CP URL for SVG/non-raster
    // or when the active media disk is private.
    let url = if is_raster && public_img_available {
        signed_custom_url(
            state.signing_key(),
            &item.path,
            &TransformParams {
                w: Some(1600),
                h: None,
                fit: MediaFit::Inside,
                fm: OutputFormat::Webp,
                q: 85,
                focal: None,
            },
        )
    } else {
        raw_cp_url
    };

    let size = item.meta.as_ref().map_or(0, |m| m.bytes);
    let width = item.meta.as_ref().and_then(|m| m.width);
    let height = item.meta.as_ref().and_then(|m| m.height);
    let dimensions = match (width, height) {
        (Some(w), Some(h)) => Some(format!("{w}×{h}")),
        _ => None,
    };

    let default_site = graph
        .config
        .default_site()
        .map_or("default", |s| s.handle.as_str());
    let alt = item
        .meta
        .as_ref()
        .and_then(|m| m.alt_for_exact_site(default_site))
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned);
    let alt_by_site = item.meta.as_ref().and_then(|m| m.alt_by_site().cloned());
    let caption = item
        .meta
        .as_ref()
        .and_then(|m| m.caption.clone())
        .filter(|s| !s.trim().is_empty());
    let credit = item
        .meta
        .as_ref()
        .and_then(|m| m.credit.clone())
        .filter(|s| !s.trim().is_empty());
    let focal_norm = item
        .meta
        .as_ref()
        .map_or(DEFAULT_FOCAL_POINT, |m| m.focal_point);
    let transcript = item.meta.as_ref().and_then(|m| {
        match m.custom.get("transcript") {
            Some(FieldValue::String(s)) if !s.trim().is_empty() => Some(s.clone()),
            _ => None,
        }
    });
    let transcript_segments = item.meta.as_ref().and_then(|m| {
        m.custom.get("transcript_segments").and_then(|fv| {
            serde_json::to_value(fv)
                .ok()
                .and_then(|val| serde_json::from_value::<Vec<AssetTranscriptSegmentDto>>(val).ok())
                .filter(|segs| !segs.is_empty())
        })
    });
    let updated_at = item.meta.as_ref().and_then(|m| m.updated_at);

    AssetItemDto {
        path: item.path.clone(),
        filename,
        folder,
        disk: item.disk.clone(),
        url,
        thumb_url,
        preview_url,
        download_url,
        mime_type,
        category,
        is_image,
        is_raster,
        is_svg,
        size,
        size_label: format_bytes(size),
        width,
        height,
        dimensions,
        missing_alt: is_image && !item.meta.as_ref().is_some_and(stoke_media::AssetMeta::has_alt),
        alt,
        alt_by_site,
        caption,
        credit,
        focal_point: normalized_to_percent_dto(focal_norm),
        focal_point_normalized: focal_norm,
        transcript,
        transcript_segments,
        updated_at: updated_at.map(|dt| dt.to_rfc3339()),
        updated_label: format_asset_timestamp(updated_at),
        backlink_count,
        backlinks,
    }
}

/// Combines directories reported by the active [`stoke_media::MediaDisk`] (ignoring `.meta` and
/// hidden dot-segments) with asset file paths to produce a deterministic hierarchical folder tree
/// across both local filesystem and S3-compatible storage backends.
fn build_folder_tree(disk_dirs: &[String], all_assets: &[AssetItemDto]) -> Vec<AssetFolderDto> {
    let mut direct_counts: HashMap<String, usize> = HashMap::new();
    let mut folder_paths: BTreeMap<String, ()> = BTreeMap::new();

    for asset in all_assets {
        *direct_counts.entry(asset.folder.clone()).or_insert(0) += 1;
        insert_folder_ancestors(&asset.folder, &mut folder_paths);
    }

    for dir in disk_dirs {
        let trimmed = dir.trim().trim_matches('/');
        if trimmed.is_empty() {
            continue;
        }
        let segments: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
        if segments.len() > MAX_FOLDER_SCAN_DEPTH
            || segments
                .iter()
                .any(|seg| seg.starts_with('.') || *seg == SIDECAR_DIR_NAME)
        {
            continue;
        }
        insert_folder_ancestors(&segments.join("/"), &mut folder_paths);
    }

    fn insert_folder_ancestors(folder: &str, out: &mut BTreeMap<String, ()>) {
        if folder.is_empty() {
            return;
        }
        let mut acc = String::new();
        for seg in folder.split('/') {
            if !acc.is_empty() {
                acc.push('/');
            }
            acc.push_str(seg);
            out.insert(acc.clone(), ());
        }
    }

    fn build_children(
        parent: &str,
        depth: usize,
        all_paths: &BTreeMap<String, ()>,
        direct_counts: &HashMap<String, usize>,
    ) -> Vec<AssetFolderDto> {
        let mut nodes = Vec::new();
        for path in all_paths.keys() {
            let item_parent = path.rsplit_once('/').map_or("", |(p, _)| p);
            if item_parent != parent {
                continue;
            }
            let name = path.rsplit('/').next().unwrap_or(path).to_owned();
            let children = build_children(path, depth + 1, all_paths, direct_counts);
            let direct_count = direct_counts.get(path).copied().unwrap_or(0);
            let child_total: usize = children.iter().map(|c| c.total_count).sum();
            nodes.push(AssetFolderDto {
                path: path.clone(),
                name,
                depth,
                direct_count,
                total_count: direct_count + child_total,
                children,
            });
        }
        nodes.sort_by(|a, b| a.name.cmp(&b.name));
        nodes
    }

    build_children("", 0, &folder_paths, &direct_counts)
}

fn asset_matches_mime_filter(asset: &AssetItemDto, filter: &str) -> bool {
    let f = filter.trim().to_ascii_lowercase();
    if f.is_empty() || f == "all" {
        return true;
    }
    match f.as_str() {
        "images" | "image" => asset.category == "image",
        "svg" => asset.is_svg,
        "documents" | "document" => asset.category == "document",
        "video" | "videos" => asset.category == "video",
        "audio" => asset.category == "audio",
        "missing_alt" | "missing-alt" => asset.missing_alt,
        pattern if pattern.contains('/') => {
            let allowlist: Vec<String> = pattern
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect();
            mime_matches_allowlist(&asset.mime_type, &allowlist)
        }
        _ => true,
    }
}

fn build_permissions(user: &User, roles: &[Role]) -> AssetPermissionsDto {
    AssetPermissionsDto {
        can_upload: roles_allow_any(user, roles, &["assets.upload", "assets.manage"], None),
        can_edit: roles_allow_any(user, roles, &["assets.edit", "assets.manage"], None),
        can_delete: roles_allow_any(user, roles, &["assets.delete", "assets.manage"], None),
        can_create_folder: roles_allow_any(user, roles, &["assets.upload", "assets.manage"], None),
    }
}

fn build_limits(state: &AppState) -> AssetLimitsDto {
    let media_cfg = state.media_service.config();
    let cfg_area = u64::from(media_cfg.max_width).saturating_mul(u64::from(media_cfg.max_height));
    let effective_pixels = cfg_area.min(HARD_MAX_DECODE_PIXELS);
    #[allow(clippy::cast_precision_loss)]
    let max_megapixels = ((effective_pixels as f64 / 1_000_000.0) * 10.0).round() / 10.0;

    AssetLimitsDto {
        max_upload_bytes: media_cfg.max_upload_bytes,
        max_upload_label: format_bytes(media_cfg.max_upload_bytes),
        max_width: media_cfg.max_width,
        max_height: media_cfg.max_height,
        max_megapixels,
        allowed_mime_types: media_cfg.allowed_mime_types.clone(),
    }
}

fn map_media_error_to_http(
    err: MediaError,
) -> laravel::Result<(StatusCode, String, &'static str)> {
    match err {
        MediaError::EmptyUpload => Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            "Uploaded file is empty.".to_owned(),
            "empty_upload",
        )),
        MediaError::FileTooLarge { size, max_bytes } => Ok((
            StatusCode::PAYLOAD_TOO_LARGE,
            format!(
                "File size ({}) exceeds the {} limit.",
                format_bytes(size),
                format_bytes(max_bytes)
            ),
            "file_too_large",
        )),
        MediaError::DisallowedMimeType { mime } => Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("File type '{mime}' is not allowed."),
            "disallowed_mime",
        )),
        MediaError::MimeMismatch { declared, detected } => Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("File content ({detected}) does not match declared type ({declared})."),
            "mime_mismatch",
        )),
        MediaError::UnsafeSvg(reason) => Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("Unsafe SVG rejected: {reason}"),
            "unsafe_svg",
        )),
        MediaError::DimensionsExceeded {
            width,
            height,
            max_width,
            max_height,
        } => {
            #[allow(clippy::cast_precision_loss)]
            let mp = (f64::from(width) * f64::from(height)) / 1_000_000.0;
            #[allow(clippy::cast_precision_loss)]
            let max_mp = (u64::from(max_width)
                .saturating_mul(u64::from(max_height))
                .min(HARD_MAX_DECODE_PIXELS) as f64)
                / 1_000_000.0;
            Ok((
                StatusCode::UNPROCESSABLE_ENTITY,
                format!(
                    "Over the {max_mp:.1} MP / {max_width}×{max_height} limit ({width}×{height}, {mp:.1} MP)."
                ),
                "dimensions_exceeded",
            ))
        }
        MediaError::UnsupportedImageDimensions(_) => Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            "Could not read image dimensions. Ensure the file is a valid image.".to_owned(),
            "invalid_image",
        )),
        MediaError::InvalidPath(_) => Ok((
            StatusCode::BAD_REQUEST,
            "Invalid asset path.".to_owned(),
            "invalid_path",
        )),
        MediaError::InvalidFocalPoint { .. } => Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            "Focal point coordinates must be within 0..=100.".to_owned(),
            "invalid_focal_point",
        )),
        MediaError::AssetNotFound(path) => Ok((
            StatusCode::NOT_FOUND,
            format!("Asset '{path}' was not found."),
            "not_found",
        )),
        MediaError::AssetAlreadyExists(path) => Ok((
            StatusCode::CONFLICT,
            format!("Asset '{path}' already exists."),
            "asset_already_exists",
        )),
        MediaError::AssetReferenced {
            path,
            referencing_entries,
        } => Ok((
            StatusCode::CONFLICT,
            format!(
                "Asset '{path}' is still referenced by {} item(s).",
                referencing_entries.len()
            ),
            "asset_referenced",
        )),
        MediaError::EtagMismatch { .. } => Ok((
            StatusCode::CONFLICT,
            "Asset metadata was modified concurrently; please refresh and retry.".to_owned(),
            "etag_mismatch",
        )),
        MediaError::SidecarSerialize(reason) => Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("Asset sidecar metadata exceeds safe storage limits: {reason}"),
            "sidecar_limit_exceeded",
        )),
        // Internal storage, filesystem I/O, or sidecar codec failures propagate as 5xx errors so
        // Laravel's error handler reports stack frames and sanitizes messages via `public_message`.
        other => Err(other.into()),
    }
}

/// Resolves a unique upload path inside `folder` (appending `-2`, `-3`, … if the filename exists).
async fn resolve_unique_upload_path(
    state: &AppState,
    folder: &str,
    sanitized_name: &str,
) -> laravel::Result<String> {
    let base_rel = if folder.is_empty() {
        sanitized_name.to_owned()
    } else {
        format!("{folder}/{sanitized_name}")
    };

    if !state
        .media_service
        .disk()
        .exists(&base_rel)
        .await
        .unwrap_or(false)
    {
        return Ok(base_rel);
    }

    let (stem, ext) = match sanitized_name.rsplit_once('.') {
        Some((s, e)) => (s, Some(e)),
        None => (sanitized_name, None),
    };

    for idx in 2..=999 {
        let candidate_name = match ext {
            Some(e) => format!("{stem}-{idx}.{e}"),
            None => format!("{stem}-{idx}"),
        };
        let candidate_rel = if folder.is_empty() {
            candidate_name
        } else {
            format!("{folder}/{candidate_name}")
        };
        if !state
            .media_service
            .disk()
            .exists(&candidate_rel)
            .await
            .unwrap_or(false)
        {
            return Ok(candidate_rel);
        }
    }

    let suffix = ulid::Ulid::generate().to_string().to_ascii_lowercase();
    let fallback_name = match ext {
        Some(e) => format!("{stem}-{suffix}.{e}"),
        None => format!("{stem}-{suffix}"),
    };
    Ok(if folder.is_empty() {
        fallback_name
    } else {
        format!("{folder}/{fallback_name}")
    })
}

/// Hydrates a lookup map of [`AssetItemDto`]s for an explicit list of asset relative paths
/// (used by `Entries/Edit` and `Globals/Edit` so `AssetField` displays thumbnails & focal points immediately).
pub(crate) async fn hydrate_assets_map(
    state: &AppState,
    graph: &ContentGraph,
    paths: &[String],
    cp_prefix: &str,
) -> HashMap<String, AssetItemDto> {
    let mut items: Vec<AssetItem> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for raw in paths {
        let clean = raw.trim().trim_start_matches('/');
        if clean.is_empty() || !seen.insert(clean.to_owned()) {
            continue;
        }
        let exists = state
            .media_service
            .disk()
            .exists(clean)
            .await
            .unwrap_or(false);
        if !exists {
            continue;
        }
        let meta = state.media_service.get_meta(clean).await.ok().flatten();
        let url = state
            .media_service
            .disk()
            .public_url(clean)
            .await
            .unwrap_or_else(|_| format!("/assets/{clean}"));
        items.push(AssetItem {
            path: clean.to_owned(),
            disk: state.media_service.disk_name().to_owned(),
            url,
            meta,
        });
    }
    let clean_paths: Vec<String> = items.iter().map(|i| i.path.clone()).collect();
    let batch_backlinks =
        compute_asset_backlinks_batch(graph, &clean_paths, cp_prefix, MAX_INLINE_ASSET_BACKLINKS);

    let mut out = HashMap::with_capacity(items.len());
    for item in items {
        let (count, backlinks) = batch_backlinks
            .get(&item.path)
            .cloned()
            .unwrap_or_default();
        let dto =
            build_asset_dto_with_backlinks(state, graph, &item, cp_prefix, count, backlinks);
        out.insert(item.path, dto);
    }
    out
}

// ============================================================================
// HTTP Handlers
// ============================================================================

/// `GET /cp/assets` — Asset Manager Inertia page (`Assets/Index`) OR JSON picker payload (`T4.10`).
pub async fn index(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    request: Request,
) -> laravel::Result<Response> {
    let config = state.content_store.config();
    let cp_prefix = config.brand.cp_prefix.trim_end_matches('/');
    let params = parse_query_map(&request);

    let folder = match sanitize_folder_rel_path(params.get("folder").map_or("", String::as_str)) {
        Ok(clean) => clean,
        Err(msg) => {
            if wants_json_api(&request) || params.get("format").map(String::as_str) == Some("json")
            {
                return Ok(json_no_store(
                    StatusCode::BAD_REQUEST,
                    json!({ "error": "invalid_folder", "message": msg }),
                ));
            }
            return Err(to_invalid_input(&[FieldError::new("folder", msg)], None).into());
        }
    };

    let q = params
        .get("q")
        .map(|s| s.trim().chars().take(128).collect::<String>())
        .unwrap_or_default();
    let q_lower = q.to_ascii_lowercase();
    let mime_filter = params
        .get("mime")
        .or_else(|| params.get("type"))
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "all".to_owned());
    let sort = match params
        .get("sort")
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("oldest") => "oldest".to_owned(),
        Some("name") => "name".to_owned(),
        Some("size") => "size".to_owned(),
        _ => "newest".to_owned(),
    };
    let select = params
        .get("select")
        .map(|s| s.trim().trim_start_matches('/').to_owned())
        .filter(|s| !s.is_empty());
    let recent_only = params.get("recent").map(String::as_str) == Some("true");
    let recursive = match params.get("recursive").map(String::as_str) {
        Some("true" | "1") => true,
        Some("false" | "0") => false,
        _ => folder.is_empty() || !q.is_empty() || recent_only,
    };

    let graph = state.content_store.load();
    let (raw_items, disk_dirs) = state
        .cached_asset_catalog()
        .await
        .map_err(|err| io::Error::other(format!("failed to list assets: {err}")))?;

    let all_paths: Vec<String> = raw_items.iter().map(|i| i.path.clone()).collect();
    let batch_backlinks =
        compute_asset_backlinks_batch(&graph, &all_paths, cp_prefix, MAX_INLINE_ASSET_BACKLINKS);

    let all_assets: Vec<AssetItemDto> = raw_items
        .iter()
        .map(|item| {
            let (count, backlinks) = batch_backlinks
                .get(&item.path)
                .cloned()
                .unwrap_or_default();
            build_asset_dto_with_backlinks(&state, &graph, item, cp_prefix, count, backlinks)
        })
        .collect();

    let folders = build_folder_tree(&disk_dirs, &all_assets);

    let total_files = all_assets.len();
    let total_bytes: u64 = all_assets.iter().map(|a| a.size).sum();

    // Folder-scoped slice before MIME/search filtering (for folder summary & missing-alt badge).
    let folder_assets: Vec<&AssetItemDto> = all_assets
        .iter()
        .filter(|asset| {
            if folder.is_empty() {
                true
            } else if recursive {
                asset.folder == folder || asset.folder.starts_with(&format!("{folder}/"))
            } else {
                asset.folder == folder
            }
        })
        .collect();

    let folder_files = folder_assets.len();
    let folder_bytes: u64 = folder_assets.iter().map(|a| a.size).sum();
    let missing_alt_count = folder_assets.iter().filter(|a| a.missing_alt).count();
    let missing_raster_alt_count = folder_assets
        .iter()
        .filter(|a| a.missing_alt && is_alt_text_raster_mime(&a.mime_type))
        .count();

    let mut filtered: Vec<AssetItemDto> = folder_assets
        .into_iter()
        .filter(|asset| asset_matches_mime_filter(asset, &mime_filter))
        .filter(|asset| {
            if q_lower.is_empty() {
                return true;
            }
            asset.filename.to_ascii_lowercase().contains(&q_lower)
                || asset.path.to_ascii_lowercase().contains(&q_lower)
                || asset
                    .alt
                    .as_deref()
                    .is_some_and(|s| s.to_ascii_lowercase().contains(&q_lower))
                || asset
                    .caption
                    .as_deref()
                    .is_some_and(|s| s.to_ascii_lowercase().contains(&q_lower))
                || asset
                    .credit
                    .as_deref()
                    .is_some_and(|s| s.to_ascii_lowercase().contains(&q_lower))
        })
        .cloned()
        .collect();

    match sort.as_str() {
        "oldest" => filtered.sort_by(|a, b| {
            a.updated_at
                .cmp(&b.updated_at)
                .then_with(|| a.path.cmp(&b.path))
        }),
        "name" => filtered.sort_by(|a, b| {
            a.filename
                .to_ascii_lowercase()
                .cmp(&b.filename.to_ascii_lowercase())
                .then_with(|| a.path.cmp(&b.path))
        }),
        "size" => filtered.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.path.cmp(&b.path))),
        _ => filtered.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.path.cmp(&b.path))
        }),
    }

    if recent_only && filtered.len() > 12 {
        filtered.truncate(12);
    }

    let roles = load_user_roles(&user).await;
    let permissions = build_permissions(&user, &roles);
    let limits = build_limits(&state);
    let disk_root_label = if folder.is_empty() {
        format!("{}/assets", state.media_service.disk_name())
    } else {
        format!("{}/assets/{folder}", state.media_service.disk_name())
    };
    let summary = AssetSummaryDto {
        total_files,
        folder_files,
        total_bytes,
        total_size_label: format_bytes(total_bytes),
        folder_bytes,
        folder_size_label: format_bytes(folder_bytes),
        missing_alt_count,
        missing_raster_alt_count,
        disk_root_label,
    };
    let filters = AssetFiltersDto {
        folder,
        q,
        mime: mime_filter,
        sort,
        select,
        recursive,
    };

    if wants_json_api(&request) || params.get("format").map(String::as_str) == Some("json") {
        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "assets": filtered,
                "folders": folders,
                "filters": filters,
                "summary": summary,
                "permissions": permissions,
                "limits": limits,
            }),
        ));
    }

    Ok(render_cp(
        "Assets/Index",
        props! {
            assets => filtered,
            folders => folders,
            filters => filters,
            summary => summary,
            permissions => permissions,
            limits => limits,
        },
    )
    .into_response())
}

/// `Cache-Control` directive for authenticated Control Panel raw asset responses.
pub(crate) const CP_ASSET_CACHE_CONTROL: &str = "private, max-age=60";

/// `Cache-Control` directive for public raw media library responses (cacheable, never `immutable`
/// because a file can be replaced in-place under the same path).
pub(crate) const PUBLIC_ASSET_CACHE_CONTROL: &str = "public, max-age=3600";

/// Options controlling how [`serve_raw_asset`] builds a raw media asset HTTP response.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RawAssetServeOptions {
    pub cache_control: &'static str,
    pub force_download: bool,
    pub is_head: bool,
}

/// Outcome of resolving and reading a raw media library asset from `state.media_service.disk()`.
pub(crate) enum RawAssetLookup {
    Served(Response),
    NotFound,
    InvalidPath,
    FileTooLarge { size: u64, max_bytes: u64 },
    IoError(MediaError),
}

/// Returns `true` if `rel_path` contains any hidden dot-prefixed segment (such as `.meta`,
/// `.META`, `.env`, `.DS_Store`, `.htaccess`, or `.hidden`), while leaving `.` and `..` to path
/// traversal validation (`400 Bad Request`).
#[must_use]
pub(crate) fn has_hidden_path_segment(rel_path: &str) -> bool {
    rel_path
        .split(['/', '\\'])
        .any(|seg| seg.starts_with('.') && seg != "." && seg != "..")
        || stoke_media::is_reserved_private_path(rel_path)
}

enum LocalAssetProbe {
    Ready {
        canonical_path: PathBuf,
        len: u64,
        fingerprint: AssetFileFingerprint,
    },
    NotFound,
    InvalidPath,
    FileTooLarge {
        size: u64,
        max_bytes: u64,
    },
    IoError(MediaError),
}

/// Validates a local-disk asset path without reading file contents:
/// - rejects traversal, control chars, backslashes, Windows prefixes, and escaping symlinks via
///   [`SafePath::resolve`] (`InvalidPath`),
/// - rejects ANY symlink along the component chain (including in-root symlinks targeting `.meta/`
///   or hidden files) (`InvalidPath`),
/// - rejects hidden dot-prefixed canonical segments (`NotFound`),
/// - checks existence, regular-file status, and `max_bytes` cap.
fn probe_safe_local_asset_file(
    disk_root: &Path,
    rel_path: &str,
    max_bytes: u64,
) -> LocalAssetProbe {
    if rel_path.contains('\0')
        || rel_path.contains('\\')
        || rel_path.chars().any(char::is_control)
    {
        return LocalAssetProbe::InvalidPath;
    }

    let canonical_root = match std::fs::canonicalize(disk_root) {
        Ok(p) if p.is_dir() => p,
        Ok(_) => return LocalAssetProbe::NotFound,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return LocalAssetProbe::NotFound,
        Err(err) => {
            return LocalAssetProbe::IoError(MediaError::Io(err));
        }
    };

    // Walk every lexical component under `canonical_root` and reject symlinks BEFORE following
    // them (defends against both escaping symlinks and in-root symlinks pointing into `.meta/`).
    let mut cursor = canonical_root.clone();
    let mut saw_normal_segment = false;
    for comp in Path::new(rel_path).components() {
        match comp {
            Component::Normal(seg) => {
                saw_normal_segment = true;
                let Some(s) = seg.to_str() else {
                    return LocalAssetProbe::InvalidPath;
                };
                if s.starts_with('.') {
                    return LocalAssetProbe::NotFound;
                }
                cursor.push(seg);
                match std::fs::symlink_metadata(&cursor) {
                    Ok(meta) => {
                        if meta.file_type().is_symlink() {
                            return LocalAssetProbe::InvalidPath;
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {
                        // Still run `SafePath::resolve` below so traversal segments later in the
                        // path (e.g. `missing/../../etc/passwd`) return `InvalidPath` (400).
                        break;
                    }
                    Err(err) => {
                        return LocalAssetProbe::IoError(MediaError::Io(err));
                    }
                }
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return LocalAssetProbe::InvalidPath;
            }
        }
    }
    if !saw_normal_segment {
        return LocalAssetProbe::NotFound;
    }

    let safe = match SafePath::resolve(&canonical_root, rel_path) {
        Ok(s) => s,
        Err(_) => return LocalAssetProbe::InvalidPath,
    };

    // Defense-in-depth: also verify the canonical relative path contains no dot-prefixed segment.
    let safe_rel = safe.relative().to_string_lossy().replace('\\', "/");
    if stoke_media::is_sidecar_path(&safe_rel) || has_hidden_path_segment(&safe_rel) {
        return LocalAssetProbe::NotFound;
    }

    let resolved = safe.into_path_buf();
    let meta = match std::fs::symlink_metadata(&resolved) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return LocalAssetProbe::NotFound,
        Err(err) => {
            return LocalAssetProbe::IoError(MediaError::Io(err));
        }
    };
    if meta.file_type().is_symlink() {
        return LocalAssetProbe::InvalidPath;
    }
    if !meta.is_file() {
        return LocalAssetProbe::NotFound;
    }
    let size = meta.len();
    if size > max_bytes {
        return LocalAssetProbe::FileTooLarge { size, max_bytes };
    }

    LocalAssetProbe::Ready {
        canonical_path: resolved,
        len: size,
        fingerprint: AssetFileFingerprint::from_metadata(&meta),
    }
}

/// Streams a local file through `blake3::Hasher` in fixed 64 KiB chunks so peak memory stays
/// O(64 KiB) regardless of file size.
fn stream_hash_local_file_blake3(path: &Path) -> Result<String, MediaError> {
    const HASH_CHUNK_BYTES: usize = 64 * 1024;
    let mut file = std::fs::File::open(path).map_err(MediaError::Io)?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; HASH_CHUNK_BYTES];
    loop {
        let n = file.read(&mut buf).map_err(MediaError::Io)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

/// Builds a bounded 64 KiB-chunked HTTP streaming body reading at most `len` bytes from `file`.
fn stream_local_file_body(file: tokio::fs::File, len: u64) -> Body {
    const STREAM_CHUNK_BYTES: usize = 64 * 1024;
    let limited = file.take(len);
    let chunk_stream = stream::try_unfold(
        (limited, vec![0u8; STREAM_CHUNK_BYTES]),
        |(mut reader, mut buf)| async move {
            let n = reader.read(&mut buf).await?;
            if n == 0 {
                Ok::<_, io::Error>(None)
            } else {
                let chunk = Bytes::copy_from_slice(&buf[..n]);
                Ok(Some((chunk, (reader, buf))))
            }
        },
    );
    Body::from_stream(chunk_stream)
}

fn attach_raw_asset_headers(
    resp: &mut Response,
    mime: &str,
    filename: &str,
    quoted_etag: &str,
    body_len: u64,
    content_range_val: Option<&str>,
    opts: RawAssetServeOptions,
) {
    let mime_essence = normalized_mime_essence(mime);
    let headers = resp.headers_mut();
    let valid_ct = HeaderValue::from_str(mime).ok();
    let effective_ct = valid_ct
        .clone()
        .unwrap_or_else(|| HeaderValue::from_static("application/octet-stream"));
    headers.insert(CONTENT_TYPE, effective_ct);
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Ok(etag_hdr) = HeaderValue::from_str(quoted_etag) {
        headers.insert(ETAG, etag_hdr);
    }
    if let Ok(cl) = HeaderValue::from_str(&body_len.to_string()) {
        headers.insert(CONTENT_LENGTH, cl);
    }
    if let Some(cr) = content_range_val
        && let Ok(cr_val) = HeaderValue::from_str(cr)
    {
        headers.insert(CONTENT_RANGE, cr_val);
    }
    headers.insert(CACHE_CONTROL, HeaderValue::from_static(opts.cache_control));

    // Sandbox SVG and non-raster documents against same-origin script execution.
    if !is_raster_transformable(&mime_essence) && mime_essence != "image/avif" {
        headers.insert(
            CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'; sandbox"),
        );
    }

    let safe_disposition_name: String = filename
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect();
    let disp_name = if safe_disposition_name.is_empty() {
        "asset".to_owned()
    } else {
        safe_disposition_name
    };
    let allow_inline = !opts.force_download
        && valid_ct.is_some()
        && (is_image_mime(&mime_essence) || is_inline_playable_media_mime(&mime_essence));
    let disposition = if allow_inline {
        format!("inline; filename=\"{disp_name}\"")
    } else {
        format!("attachment; filename=\"{disp_name}\"")
    };
    if let Ok(val) = HeaderValue::from_str(&disposition) {
        headers.insert(CONTENT_DISPOSITION, val);
    }
}

/// Shared raw asset reader and HTTP response builder used by both Control Panel
/// (`GET /cp/assets/file/{*path}`) and stateless public media delivery (`public::resolve`).
///
/// Enforces disk `SafePath` traversal & symlink guards, rejects `.meta` sidecars and dotfiles,
/// computes a strong BLAKE3 `ETag` (cached by on-disk metadata fingerprint on local disks) with
/// `If-None-Match` (`304 Not Modified`) support, streams local files in bounded 64 KiB chunks for
/// `200`/`206` (zero body reads on `HEAD`/`304`/`416`), emits `X-Content-Type-Options: nosniff`,
/// applies a sandbox CSP on SVGs and non-raster files, and forces `Content-Disposition: attachment`
/// on non-images.
pub(crate) async fn serve_raw_asset(
    state: &AppState,
    request: &Request,
    rel_path: &str,
    opts: RawAssetServeOptions,
) -> RawAssetLookup {
    if rel_path.is_empty()
        || stoke_media::is_sidecar_path(rel_path)
        || has_hidden_path_segment(rel_path)
    {
        return RawAssetLookup::NotFound;
    }

    let max_bytes = state
        .media_service
        .config()
        .max_upload_bytes
        .max(64 * 1024 * 1024);

    // Local-disk fast path: probe metadata without buffering, cache BLAKE3 ETags by
    // `(len, mtime, ctime, ino)`, serve `HEAD`/`304`/`416` with zero body reads, and stream
    // `200`/`206` bodies in 64 KiB chunks.
    if let Some(disk_root) = state.media_service.disk().local_path("") {
        let rel_owned = rel_path.to_owned();
        let probe = match tokio::task::spawn_blocking(move || {
            probe_safe_local_asset_file(&disk_root, &rel_owned, max_bytes)
        })
        .await
        {
            Ok(probe) => probe,
            Err(err) => {
                return RawAssetLookup::IoError(MediaError::Storage(format!(
                    "asset probe task failed: {err}"
                )));
            }
        };

        let (canonical_path, total_len, fingerprint) = match probe {
            LocalAssetProbe::Ready {
                canonical_path,
                len,
                fingerprint,
            } => (canonical_path, len, fingerprint),
            LocalAssetProbe::NotFound => return RawAssetLookup::NotFound,
            LocalAssetProbe::InvalidPath => return RawAssetLookup::InvalidPath,
            LocalAssetProbe::FileTooLarge { size, max_bytes } => {
                return RawAssetLookup::FileTooLarge { size, max_bytes };
            }
            LocalAssetProbe::IoError(err) => return RawAssetLookup::IoError(err),
        };

        let etag_hex = if let Some(cached) = state.cached_asset_etag(&canonical_path, fingerprint) {
            cached
        } else {
            let hash_path = canonical_path.clone();
            let computed = match tokio::task::spawn_blocking(move || {
                stream_hash_local_file_blake3(&hash_path)
            })
            .await
            {
                Ok(Ok(hex)) => hex,
                Ok(Err(MediaError::Io(source)))
                    if source.kind() == io::ErrorKind::NotFound =>
                {
                    return RawAssetLookup::NotFound;
                }
                Ok(Err(err)) => return RawAssetLookup::IoError(err),
                Err(err) => {
                    return RawAssetLookup::IoError(MediaError::Storage(format!(
                        "asset hash task failed: {err}"
                    )));
                }
            };
            state.store_asset_etag(canonical_path.clone(), fingerprint, computed.clone());
            computed
        };

        let quoted_etag = format!("\"{etag_hex}\"");
        if if_none_match_matches(request, &etag_hex) {
            let mut resp = StatusCode::NOT_MODIFIED.into_response();
            let headers = resp.headers_mut();
            if let Ok(etag_hdr) = HeaderValue::from_str(&quoted_etag) {
                headers.insert(ETAG, etag_hdr);
            }
            headers.insert(CACHE_CONTROL, HeaderValue::from_static(opts.cache_control));
            headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
            return RawAssetLookup::Served(resp);
        }

        let filename = rel_path.rsplit('/').next().unwrap_or("asset");
        let mime = state
            .media_service
            .get_meta(rel_path)
            .await
            .ok()
            .flatten()
            .map(|m| m.mime)
            .unwrap_or_else(|| guess_mime_from_filename(filename).to_owned());

        if opts.is_head {
            let mut resp = StatusCode::OK.into_response();
            attach_raw_asset_headers(
                &mut resp,
                &mime,
                filename,
                &quoted_etag,
                total_len,
                None,
                opts,
            );
            return RawAssetLookup::Served(resp);
        }

        let range_header = request
            .header("range")
            .or_else(|| {
                request
                    .headers()
                    .get(RANGE)
                    .and_then(|v| v.to_str().ok())
            })
            .map(str::to_owned);

        let (status, start_offset, body_len, content_range_val) =
            if let Some(raw_range) = range_header {
                match parse_single_byte_range(&raw_range, total_len) {
                    ByteRangeOutcome::Range(start, end_inclusive) => (
                        StatusCode::PARTIAL_CONTENT,
                        start,
                        end_inclusive - start + 1,
                        Some(format!("bytes {start}-{end_inclusive}/{total_len}")),
                    ),
                    ByteRangeOutcome::Unsatisfiable => {
                        let mut resp = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
                        if let Ok(val) = HeaderValue::from_str(&format!("bytes */{total_len}")) {
                            resp.headers_mut().insert(CONTENT_RANGE, val);
                        }
                        resp.headers_mut()
                            .insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
                        return RawAssetLookup::Served(resp);
                    }
                    ByteRangeOutcome::Ignore => (StatusCode::OK, 0, total_len, None),
                }
            } else {
                (StatusCode::OK, 0, total_len, None)
            };

        let mut file = match tokio::fs::File::open(&canonical_path).await {
            Ok(f) => f,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return RawAssetLookup::NotFound,
            Err(err) => {
                return RawAssetLookup::IoError(MediaError::Io(err));
            }
        };
        if start_offset > 0
            && let Err(err) = file.seek(SeekFrom::Start(start_offset)).await
        {
            return RawAssetLookup::IoError(MediaError::Io(err));
        }

        let mut resp = (status, stream_local_file_body(file, body_len)).into_response();
        attach_raw_asset_headers(
            &mut resp,
            &mime,
            filename,
            &quoted_etag,
            body_len,
            content_range_val.as_deref(),
            opts,
        );
        return RawAssetLookup::Served(resp);
    }

    // Remote disk fallback (e.g. S3, reachable only via authenticated `/cp/assets/file/*`).
    let bytes = match state.media_service.disk().get_bytes(rel_path, max_bytes).await {
        Ok(Some(data)) => data,
        Ok(None) => return RawAssetLookup::NotFound,
        Err(MediaError::InvalidPath(_)) => return RawAssetLookup::InvalidPath,
        Err(MediaError::FileTooLarge { size, max_bytes }) => {
            return RawAssetLookup::FileTooLarge { size, max_bytes };
        }
        Err(err) => return RawAssetLookup::IoError(err),
    };

    let filename = rel_path.rsplit('/').next().unwrap_or("asset");
    let mime = state
        .media_service
        .get_meta(rel_path)
        .await
        .ok()
        .flatten()
        .map(|m| m.mime)
        .unwrap_or_else(|| guess_mime_from_filename(filename).to_owned());

    const INLINE_HASH_THRESHOLD_BYTES: usize = 256 * 1024;
    let (bytes, etag_hex) = if bytes.len() > INLINE_HASH_THRESHOLD_BYTES {
        match tokio::task::spawn_blocking(move || {
            let hash = blake3::hash(&bytes).to_hex().to_string();
            (bytes, hash)
        })
        .await
        {
            Ok(pair) => pair,
            Err(err) => {
                return RawAssetLookup::IoError(MediaError::Storage(format!(
                    "asset hash task failed: {err}"
                )));
            }
        }
    } else {
        let hash = blake3::hash(&bytes).to_hex().to_string();
        (bytes, hash)
    };
    let quoted_etag = format!("\"{etag_hex}\"");

    if if_none_match_matches(request, &etag_hex) {
        let mut resp = StatusCode::NOT_MODIFIED.into_response();
        let headers = resp.headers_mut();
        if let Ok(etag_hdr) = HeaderValue::from_str(&quoted_etag) {
            headers.insert(ETAG, etag_hdr);
        }
        headers.insert(CACHE_CONTROL, HeaderValue::from_static(opts.cache_control));
        headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
        return RawAssetLookup::Served(resp);
    }

    let total_len = bytes.len() as u64;
    let payload = Bytes::from(bytes);
    let (status, body_bytes, body_len, content_range_val) = if opts.is_head {
        (StatusCode::OK, Bytes::new(), total_len, None)
    } else {
        let range_header = request
            .header("range")
            .or_else(|| {
                request
                    .headers()
                    .get(RANGE)
                    .and_then(|v| v.to_str().ok())
            })
            .map(str::to_owned);

        if let Some(raw_range) = range_header {
            match parse_single_byte_range(&raw_range, total_len) {
                ByteRangeOutcome::Range(start, end_inclusive) => {
                    let slice = payload.slice((start as usize)..=(end_inclusive as usize));
                    let len = slice.len() as u64;
                    (
                        StatusCode::PARTIAL_CONTENT,
                        slice,
                        len,
                        Some(format!("bytes {start}-{end_inclusive}/{total_len}")),
                    )
                }
                ByteRangeOutcome::Unsatisfiable => {
                    let mut resp = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
                    if let Ok(val) = HeaderValue::from_str(&format!("bytes */{total_len}")) {
                        resp.headers_mut().insert(CONTENT_RANGE, val);
                    }
                    resp.headers_mut()
                        .insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
                    return RawAssetLookup::Served(resp);
                }
                ByteRangeOutcome::Ignore => (StatusCode::OK, payload, total_len, None),
            }
        } else {
            (StatusCode::OK, payload, total_len, None)
        }
    };

    let mut resp = if opts.is_head {
        status.into_response()
    } else {
        (status, body_bytes).into_response()
    };
    attach_raw_asset_headers(
        &mut resp,
        &mime,
        filename,
        &quoted_etag,
        body_len,
        content_range_val.as_deref(),
        opts,
    );

    RawAssetLookup::Served(resp)
}

/// `GET /cp/assets/file/{*path}` — Authenticated raw asset preview / download stream (`T4.10`).
///
/// Enforces `SafePath`, rejects `.meta` sidecars, sets `X-Content-Type-Options: nosniff`,
/// and applies `Content-Security-Policy: default-src 'none'; sandbox` on SVGs & non-raster files
/// so user-uploaded documents or SVGs can never execute script in the CP origin.
pub async fn serve_file(
    Params(path): Params<String>,
    state: Inject<AppState>,
    request: Request,
) -> laravel::Result<Response> {
    let is_head = *request.method() == Method::HEAD;
    let trimmed = path.trim().trim_start_matches('/');
    let params = parse_query_map(&request);
    let force_download = params.get("download").map(String::as_str) == Some("1");

    match serve_raw_asset(
        &state,
        &request,
        trimmed,
        RawAssetServeOptions {
            cache_control: CP_ASSET_CACHE_CONTROL,
            force_download,
            is_head,
        },
    )
    .await
    {
        RawAssetLookup::Served(resp) => Ok(resp),
        RawAssetLookup::NotFound => Ok(not_found_response(&request, "Asset not found.")),
        RawAssetLookup::InvalidPath => {
            Ok((StatusCode::BAD_REQUEST, "Invalid asset path.").into_response())
        }
        RawAssetLookup::FileTooLarge { size, max_bytes } => Ok(cp_json_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "file_too_large",
            format!(
                "Asset size ({}) exceeds the {} limit.",
                format_bytes(size),
                format_bytes(max_bytes)
            ),
        )),
        RawAssetLookup::IoError(err) => {
            tracing::error!(error = %err, path = %trimmed, "failed reading CP asset file");
            Ok((StatusCode::INTERNAL_SERVER_ERROR, "Failed to read asset.").into_response())
        }
    }
}

enum ByteRangeOutcome {
    Range(u64, u64),
    Unsatisfiable,
    Ignore,
}

fn parse_single_byte_range(header: &str, total_len: u64) -> ByteRangeOutcome {
    let trimmed = header.trim();
    let Some(spec) = trimmed
        .strip_prefix("bytes=")
        .or_else(|| trimmed.strip_prefix("BYTES="))
    else {
        return ByteRangeOutcome::Ignore;
    };
    // Multi-range requests fall back to full `200 OK` (standard RFC 9110 behavior).
    if spec.contains(',') {
        return ByteRangeOutcome::Ignore;
    }
    if total_len == 0 {
        return ByteRangeOutcome::Unsatisfiable;
    }
    let Some((raw_start, raw_end)) = spec.split_once('-') else {
        return ByteRangeOutcome::Ignore;
    };
    let start_s = raw_start.trim();
    let end_s = raw_end.trim();
    if start_s.is_empty() {
        // Suffix byte range: `bytes=-N`
        let Ok(suffix) = end_s.parse::<u64>() else {
            return ByteRangeOutcome::Ignore;
        };
        if suffix == 0 {
            return ByteRangeOutcome::Unsatisfiable;
        }
        let start = total_len.saturating_sub(suffix);
        return ByteRangeOutcome::Range(start, total_len - 1);
    }
    let Ok(start) = start_s.parse::<u64>() else {
        return ByteRangeOutcome::Ignore;
    };
    if start >= total_len {
        return ByteRangeOutcome::Unsatisfiable;
    }
    let end = if end_s.is_empty() {
        total_len - 1
    } else {
        let Ok(parsed_end) = end_s.parse::<u64>() else {
            return ByteRangeOutcome::Ignore;
        };
        if parsed_end < start {
            return ByteRangeOutcome::Unsatisfiable;
        }
        parsed_end.min(total_len - 1)
    };
    ByteRangeOutcome::Range(start, end)
}

fn is_inline_playable_media_mime(mime: &str) -> bool {
    matches!(
        mime.trim().to_ascii_lowercase().as_str(),
        "audio/mpeg"
            | "audio/mp3"
            | "audio/wav"
            | "audio/x-wav"
            | "audio/mp4"
            | "audio/x-m4a"
            | "audio/m4a"
            | "audio/ogg"
            | "audio/webm"
            | "audio/flac"
            | "audio/aac"
            | "video/mp4"
            | "video/webm"
            | "video/ogg"
            | "video/quicktime"
    )
}

/// `POST /cp/assets/upload` — Multipart asset upload with full security validation (`T4.10`).
///
/// Compatible with both `Assets/Index.tsx` / `MediaPickerModal.tsx` AND `AesopEditor.tsx`
/// drag-drop/paste uploads (`{ ok, url, path, alt, thumbUrl, previewUrl, asset }`).
pub async fn upload(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    request: Request,
) -> laravel::Result<Response> {
    let config = state.content_store.config();
    let cp_prefix = config.brand.cp_prefix.trim_end_matches('/');

    let input: AssetUploadInput = request.validate().await?;
    let max_bytes = state.media_service.config().max_upload_bytes;

    if input.file.size() == 0 {
        return Ok(json_no_store(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({
                "error": "empty_upload",
                "message": "Uploaded file is empty.",
            }),
        ));
    }
    if input.file.size() > max_bytes {
        return Ok(json_no_store(
            StatusCode::PAYLOAD_TOO_LARGE,
            json!({
                "error": "file_too_large",
                "message": format!(
                    "File size ({}) exceeds the {} upload limit.",
                    format_bytes(input.file.size()),
                    format_bytes(max_bytes)
                ),
            }),
        ));
    }

    let is_replace = input
        .replace_path
        .as_deref()
        .map(str::trim)
        .is_some_and(|s| !s.is_empty());

    let target_rel_path = if let Some(raw_replace) = input
        .replace_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        // Replacing an existing asset in-place requires edit/manage privilege, not upload-only.
        let roles = load_user_roles(&user).await;
        if !roles_allow_any(&user, &roles, &["assets.edit", "assets.manage"], None) {
            return Ok(json_no_store(
                StatusCode::FORBIDDEN,
                json!({
                    "error": "forbidden",
                    "permission": "assets.edit",
                    "message": "Replacing existing assets requires the `assets.edit` permission.",
                }),
            ));
        }

        let clean = raw_replace.trim_start_matches('/');
        match normalize_asset_rel_path(clean) {
            Ok(path)
                if !stoke_media::is_sidecar_path(&path)
                    && stoke_media::sidecar_path_for(&path).is_ok() =>
            {
                path
            }
            _ => {
                return Ok(json_no_store(
                    StatusCode::BAD_REQUEST,
                    json!({
                        "error": "invalid_path",
                        "message": "Invalid target replacement path.",
                    }),
                ));
            }
        }
    } else {
        let folder = match sanitize_folder_rel_path(input.folder.as_deref().unwrap_or("")) {
            Ok(f) => f,
            Err(msg) => {
                return Ok(json_no_store(
                    StatusCode::BAD_REQUEST,
                    json!({
                        "error": "invalid_folder",
                        "message": msg,
                    }),
                ));
            }
        };
        let sanitized_name = match sanitize_upload_filename(input.file.client_name()) {
            Ok(name) => name,
            Err(msg) => {
                return Ok(json_no_store(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    json!({
                        "error": "invalid_filename",
                        "message": msg,
                    }),
                ));
            }
        };
        resolve_unique_upload_path(&state, &folder, &sanitized_name).await?
    };

    let bytes = input
        .file
        .bytes()
        .await
        .map_err(|err| io::Error::other(format!("failed to read uploaded file: {err}")))?;

    // Only forward explicit non-generic declared MIME types so browsers sending
    // `application/octet-stream` still pass strict magic-byte sniffing, while spoofed specific
    // MIME declarations fail closed with `MimeMismatch`.
    let declared_mime = input
        .file
        .client_content_type()
        .map(str::trim)
        .filter(|m| !m.is_empty() && !m.eq_ignore_ascii_case("application/octet-stream"));

    let mut uploaded = match state
        .media_service
        .upload(&target_rel_path, bytes, declared_mime)
        .await
    {
        Ok(item) => {
            state.invalidate_assets_count_cache();
            item
        }
        Err(err) => {
            let (status, message, code) = map_media_error_to_http(err)?;
            return Ok(cp_json_error(status, code, message));
        }
    };

    // Apply optional initial alt / caption / credit fields if supplied alongside the upload.
    let clean_alt = input
        .alt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(MAX_META_TEXT_CHARS).collect::<String>());
    let clean_caption = input
        .caption
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(MAX_META_TEXT_CHARS).collect::<String>());
    let clean_credit = input
        .credit
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(MAX_META_TEXT_CHARS).collect::<String>());

    if clean_alt.is_some() || clean_caption.is_some() || clean_credit.is_some() {
        let mut patch = AssetMetaUpdate::new();
        if let Some(a) = clean_alt {
            patch = patch.with_alt(Some(a));
        }
        if let Some(c) = clean_caption {
            patch = patch.with_caption(Some(c));
        }
        if let Some(cr) = clean_credit {
            patch = patch.with_credit(Some(cr));
        }
        if let Ok(updated_meta) = state.media_service.update_meta(&uploaded.path, patch).await {
            state.invalidate_media_metadata_cache(Some(&uploaded.path));
            uploaded.meta = Some(updated_meta);
        }
    }

    let graph = state.content_store.load();
    let dto = build_asset_dto(&state, &graph, &uploaded, cp_prefix);

    record_cp_audit(
        &user,
        "assets.upload",
        Some(dto.path.clone()),
        Some(format!("Uploaded {} ({})", dto.filename, dto.size_label)),
        None,
        uploaded.meta.as_ref().and_then(|m| m.content_hash.clone()),
    )
    .await;

    state
        .auto_commit_media_if_enabled(
            &[dto.path.as_str()],
            if is_replace { "replace" } else { "upload" },
            &dto.path,
            &stoke_git::GitAuthor::new(&user.name, &user.email),
        )
        .await;

    Ok(json_no_store(
        StatusCode::CREATED,
        json!({
            "ok": true,
            "url": dto.url,
            "path": dto.path,
            "alt": dto.alt,
            "thumbUrl": dto.thumb_url,
            "previewUrl": dto.preview_url,
            "asset": dto,
        }),
    ))
}

/// `POST /cp/assets/crop` — Crops an original raster image (JPEG, PNG, or WebP) on the server
/// and saves the result as a new asset in the same folder without overwriting any existing file (`V2.5`).
pub async fn crop(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    mut request: Request,
) -> laravel::Result<Response> {
    let config = state.content_store.config();
    let cp_prefix = config.brand.cp_prefix.trim_end_matches('/');
    let payload: CropAssetPayload = read_json_payload(&mut request).await?;

    let raw_path = payload.path.trim();
    if raw_path.is_empty()
        || raw_path.starts_with('/')
        || raw_path.contains("..")
        || raw_path.contains('\\')
        || stoke_media::is_sidecar_path(raw_path)
        || has_hidden_path_segment(raw_path)
    {
        return Ok(cp_json_error(
            StatusCode::BAD_REQUEST,
            "invalid_path",
            "Invalid asset path.",
        ));
    }

    let clean_path = match normalize_asset_rel_path(raw_path) {
        Ok(norm)
            if !stoke_media::is_sidecar_path(&norm)
                && !has_hidden_path_segment(&norm)
                && stoke_media::sidecar_path_for(&norm).is_ok() =>
        {
            norm
        }
        _ => {
            return Ok(cp_json_error(
                StatusCode::BAD_REQUEST,
                "invalid_path",
                "Invalid asset path.",
            ));
        }
    };

    // Validate filename syntax, length, and alphanumeric content BEFORE decoding pixels.
    if let Err((status, code, message)) = sanitize_crop_filename_stem(&payload.filename, None) {
        return Ok(cp_json_error(status, code, message));
    }

    let crop_req = CropRequest {
        x: payload.crop.x,
        y: payload.crop.y,
        width: payload.crop.width,
        height: payload.crop.height,
        output_width: payload.output_width,
        output_height: payload.output_height,
    };

    let cropped = match state.image_transformer.crop_asset(&clean_path, crop_req).await {
        Ok(result) => result,
        Err(err) => {
            let (status, message, code) = map_crop_transform_error(err)?;
            return Ok(cp_json_error(status, code, message));
        }
    };

    let stem = match sanitize_crop_filename_stem(&payload.filename, Some(cropped.format)) {
        Ok(s) => s,
        Err((status, code, message)) => return Ok(cp_json_error(status, code, message)),
    };

    let folder = clean_path
        .rsplit_once('/')
        .map_or("", |(parent, _)| parent);
    let ext = crop_extension_for_source(&clean_path, cropped.format);

    let (mut saved, renamed) = match upload_unique_cropped_asset(
        &state,
        folder,
        &stem,
        ext,
        cropped.bytes,
        cropped.format.mime_type(),
    )
    .await
    {
        Ok(pair) => {
            state.invalidate_assets_count_cache();
            state.invalidate_media_metadata_cache(Some(&pair.0.path));
            pair
        }
        Err(err) => {
            let (status, message, code) = map_media_error_to_http(err)?;
            return Ok(cp_json_error(status, code, message));
        }
    };

    // Copy alt, caption, credit, and custom metadata (excluding transcript fields) and project
    // the source focal point into the cropped coordinate space.
    let source_meta = state
        .media_service
        .get_meta(&clean_path)
        .await
        .ok()
        .flatten();
    let source_focal = source_meta
        .as_ref()
        .map_or(DEFAULT_FOCAL_POINT, |m| m.focal_point);
    let projected_focal = project_focal_point_to_crop(
        source_focal,
        payload.crop.x,
        payload.crop.y,
        payload.crop.width,
        payload.crop.height,
    );

    let mut core_patch = AssetMetaUpdate::new().with_focal_point(projected_focal);
    let mut custom_to_copy = None;
    if let Some(meta) = source_meta {
        if let Some(alt) = meta.alt.filter(|a| !a.is_empty()) {
            core_patch = core_patch.with_alt(Some(alt));
        }
        if let Some(caption) = meta.caption.filter(|s| !s.trim().is_empty()) {
            core_patch = core_patch.with_caption(Some(caption));
        }
        if let Some(credit) = meta.credit.filter(|s| !s.trim().is_empty()) {
            core_patch = core_patch.with_credit(Some(credit));
        }
        if !meta.custom.is_empty() {
            let mut copied_custom = meta.custom;
            copied_custom.shift_remove("transcript");
            copied_custom.shift_remove("transcript_segments");
            if !copied_custom.is_empty() {
                custom_to_copy = Some(copied_custom);
            }
        }
    }

    let had_custom = custom_to_copy.is_some();
    let full_patch = match custom_to_copy {
        Some(custom) => core_patch.clone().with_custom(custom),
        None => core_patch.clone(),
    };

    match state.media_service.update_meta(&saved.path, full_patch).await {
        Ok(updated_meta) => {
            state.invalidate_media_metadata_cache(Some(&saved.path));
            saved.meta = Some(updated_meta);
        }
        Err(MediaError::SidecarSerialize(reason)) if had_custom => {
            tracing::warn!(
                path = %saved.path,
                source = %clean_path,
                reason = %reason,
                "copied custom metadata exceeded sidecar limit; retrying with core metadata only"
            );
            match state.media_service.update_meta(&saved.path, core_patch).await {
                Ok(updated_meta) => {
                    state.invalidate_media_metadata_cache(Some(&saved.path));
                    saved.meta = Some(updated_meta);
                }
                Err(fallback_err) => {
                    tracing::warn!(
                        path = %saved.path,
                        source = %clean_path,
                        error = %fallback_err,
                        "failed to persist core metadata onto cropped asset"
                    );
                }
            }
        }
        Err(err) => {
            tracing::warn!(
                path = %saved.path,
                source = %clean_path,
                error = %err,
                "failed to copy metadata onto cropped asset"
            );
        }
    }

    let graph = state.content_store.load();
    let dto = build_asset_dto(&state, &graph, &saved, cp_prefix);

    record_cp_audit(
        &user,
        "assets.crop",
        Some(dto.path.clone()),
        Some(format!(
            "Cropped {} to {} ({}×{})",
            clean_path, dto.filename, cropped.width, cropped.height
        )),
        None,
        saved.meta.as_ref().and_then(|m| m.content_hash.clone()),
    )
    .await;

    state
        .auto_commit_media_if_enabled(
            &[dto.path.as_str()],
            "crop",
            &dto.path,
            &stoke_git::GitAuthor::new(&user.name, &user.email),
        )
        .await;

    Ok(json_no_store(
        StatusCode::CREATED,
        json!({
            "ok": true,
            "url": dto.url,
            "path": dto.path,
            "alt": dto.alt,
            "thumbUrl": dto.thumb_url,
            "previewUrl": dto.preview_url,
            "asset": dto,
            "renamed": renamed,
        }),
    ))
}

/// `POST /cp/assets/folders` — Creates a sanitized folder directory inside `storage.asset_root` (`T4.10`).
pub async fn create_folder(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    session: Session,
    input: ValidRequest<CreateFolderInput>,
) -> laravel::Result<Response> {
    let config = state.content_store.config();
    let cp_prefix = config.brand.cp_prefix.trim_end_matches('/');
    let (payload, request) = input.into_parts();

    let parent = match sanitize_folder_rel_path(payload.parent.as_deref().unwrap_or("")) {
        Ok(p) => p,
        Err(msg) => return Err(to_invalid_input(&[FieldError::new("parent", msg)], None).into()),
    };
    let name = match sanitize_folder_name(&payload.name) {
        Ok(n) => n,
        Err(msg) => return Err(to_invalid_input(&[FieldError::new("name", msg)], None).into()),
    };

    let rel_folder = if parent.is_empty() {
        name.clone()
    } else {
        format!("{parent}/{name}")
    };

    if is_reserved_private_path(&rel_folder) {
        return Err(to_invalid_input(
            &[FieldError::new("name", "Invalid folder path.")],
            None,
        )
        .into());
    }

    match state
        .media_service
        .disk()
        .create_directory(&rel_folder)
        .await
    {
        Ok(()) => {}
        Err(MediaError::InvalidPath(_)) => {
            return Err(to_invalid_input(
                &[FieldError::new("name", "Invalid folder path.")],
                None,
            )
            .into());
        }
        Err(err) => return Err(err.into()),
    }

    state.invalidate_assets_count_cache();

    record_cp_audit(
        &user,
        "assets.folder.create",
        Some(rel_folder.clone()),
        Some(format!("Created asset folder '{rel_folder}'")),
        None,
        None,
    )
    .await;

    if wants_json_api(&request) {
        return Ok(json_no_store(
            StatusCode::CREATED,
            json!({
                "ok": true,
                "path": rel_folder,
                "name": name,
                "message": format!("Created folder \"{name}\"."),
                "folder": {
                    "path": rel_folder,
                    "name": name,
                },
            }),
        ));
    }

    session.flash("success", format!("Created folder \"{name}\"."));
    Ok(Redirect::to(format!(
        "{cp_prefix}/assets?folder={}",
        encode_url_path(&rel_folder)
    ))
    .into_response())
}

/// `PUT /cp/assets/meta` — Atomically updates sidecar `.meta/*.yaml` metadata (`T4.10`).
///
/// Accepts `alt`, `caption`, `credit`, and `focalPoint` / `focal_point` in percentage `0..=100`
/// (clamped strictly to `0..=100` and stored normalized `0.0..=1.0` in deterministic YAML).
pub async fn update_meta(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    session: Session,
    mut request: Request,
) -> laravel::Result<Response> {
    let config = state.content_store.config();
    let cp_prefix = config.brand.cp_prefix.trim_end_matches('/');
    let payload: UpdateAssetMetaPayload = read_json_payload(&mut request).await?;

    let clean_path = payload.path.trim().trim_start_matches('/');
    if clean_path.is_empty() || stoke_media::sidecar_path_for(clean_path).is_err() {
        return Err(to_invalid_input(
            &[FieldError::new("path", "Invalid asset path.")],
            None,
        )
        .into());
    }

    let mut patch = AssetMetaUpdate::new();
    let default_site_handle = config.default_site().map(|s| s.handle.clone());
    let target_site = payload
        .site
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    if let Some(ref site_handle) = target_site
        && config.site(site_handle).is_none()
    {
        return Err(to_invalid_input(
            &[FieldError::new(
                "site",
                format!("Unknown site handle '{site_handle}'."),
            )],
            None,
        )
        .into());
    }

    if let Some(raw_map) = payload.alt_by_site {
        let mut clean_map = indexmap::IndexMap::with_capacity(raw_map.len());
        let mut seen_sites = std::collections::HashSet::with_capacity(raw_map.len());
        for (site_k, raw_v) in raw_map {
            let trimmed_k = site_k.trim();
            if trimmed_k.is_empty()
                || trimmed_k.len() > 64
                || !trimmed_k
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            {
                return Err(to_invalid_input(
                    &[FieldError::new(
                        "altBySite",
                        format!("Invalid site key '{site_k}'."),
                    )],
                    None,
                )
                .into());
            }
            if config.site(trimmed_k).is_none() {
                return Err(to_invalid_input(
                    &[FieldError::new(
                        "altBySite",
                        format!("Unknown site handle '{trimmed_k}'."),
                    )],
                    None,
                )
                .into());
            }
            if !seen_sites.insert(trimmed_k.to_owned()) {
                return Err(to_invalid_input(
                    &[FieldError::new(
                        "altBySite",
                        format!("Duplicate site handle '{trimmed_k}' in localized alt map."),
                    )],
                    None,
                )
                .into());
            }
            let trimmed_v = raw_v.trim();
            if trimmed_v.chars().count() > MAX_META_TEXT_CHARS {
                return Err(to_invalid_input(
                    &[FieldError::new(
                        "altBySite",
                        format!("Alt text cannot exceed {MAX_META_TEXT_CHARS} characters."),
                    )],
                    None,
                )
                .into());
            }
            if !trimmed_v.is_empty() {
                clean_map.insert(trimmed_k.to_owned(), trimmed_v.to_owned());
            }
        }
        patch = patch.with_alt(
            (!clean_map.is_empty()).then_some(stoke_media::LocalizedText::Localized(clean_map)),
        );
    } else if let Some(raw_alt) = payload.alt {
        let trimmed = raw_alt.trim();
        if trimmed.chars().count() > MAX_META_TEXT_CHARS {
            return Err(to_invalid_input(
                &[FieldError::new(
                    "alt",
                    format!("Alt text cannot exceed {MAX_META_TEXT_CHARS} characters."),
                )],
                None,
            )
            .into());
        }
        if let Some(site_handle) = target_site {
            patch = patch.with_alt_for_site(
                site_handle,
                (!trimmed.is_empty()).then(|| trimmed.to_owned()),
                default_site_handle,
            );
        } else {
            // Atomically preserve sibling languages under `MediaService::write_lock` when the
            // existing sidecar already stores a localized map (no pre-lock TOCTOU race).
            patch = patch.with_alt_preserving_localized(
                (!trimmed.is_empty()).then(|| trimmed.to_owned()),
                default_site_handle,
            );
        }
    }

    if let Some(raw_caption) = payload.caption {
        let trimmed = raw_caption.trim();
        if trimmed.chars().count() > MAX_META_TEXT_CHARS {
            return Err(to_invalid_input(
                &[FieldError::new(
                    "caption",
                    format!("Caption cannot exceed {MAX_META_TEXT_CHARS} characters."),
                )],
                None,
            )
            .into());
        }
        patch = patch.with_caption((!trimmed.is_empty()).then(|| trimmed.to_owned()));
    }

    if let Some(raw_credit) = payload.credit {
        let trimmed = raw_credit.trim();
        if trimmed.chars().count() > MAX_META_TEXT_CHARS {
            return Err(to_invalid_input(
                &[FieldError::new(
                    "credit",
                    format!("Credit cannot exceed {MAX_META_TEXT_CHARS} characters."),
                )],
                None,
            )
            .into());
        }
        patch = patch.with_credit((!trimmed.is_empty()).then(|| trimmed.to_owned()));
    }

    if let Some(fp) = payload.focal_point {
        let (x, y) = match fp {
            IncomingFocalPoint::Object { x, y } => (x, y),
            IncomingFocalPoint::Tuple([x, y]) => (x, y),
        };
        let normalized = match clamp_focal_percent_to_normalized(x, y) {
            Ok(coords) => coords,
            Err(msg) => {
                return Err(to_invalid_input(&[FieldError::new("focalPoint", msg)], None).into());
            }
        };
        patch = patch.with_focal_point(normalized);
    }

    if payload.transcript.is_some() || payload.transcript_segments.is_some() {
        let mut combined_bytes: usize = 0;

        if let Some(raw_transcript) = payload.transcript {
            let trimmed = raw_transcript.trim();
            combined_bytes = combined_bytes.saturating_add(trimmed.len());
            if combined_bytes > MAX_META_TRANSCRIPT_BYTES {
                return Err(to_invalid_input(
                    &[FieldError::new(
                        "transcript",
                        format!(
                            "Transcript exceeds {MAX_META_TRANSCRIPT_BYTES} byte sidecar limit."
                        ),
                    )],
                    None,
                )
                .into());
            }
            if trimmed.is_empty() {
                patch = patch.without_custom_key("transcript");
            } else {
                patch =
                    patch.with_custom_entry("transcript", FieldValue::String(trimmed.to_owned()));
            }
        }

        if let Some(segments) = payload.transcript_segments {
            if segments.len() > MAX_META_TRANSCRIPT_SEGMENTS {
                return Err(to_invalid_input(
                    &[FieldError::new(
                        "transcriptSegments",
                        format!(
                            "Transcript cannot store more than {MAX_META_TRANSCRIPT_SEGMENTS} diarized segments in sidecar metadata."
                        ),
                    )],
                    None,
                )
                .into());
            }
            let serialized_bytes = serde_json::to_vec(&segments)
                .map(|v| v.len())
                .unwrap_or(usize::MAX);
            combined_bytes = combined_bytes.saturating_add(serialized_bytes);
            if combined_bytes > MAX_META_TRANSCRIPT_BYTES {
                return Err(to_invalid_input(
                    &[FieldError::new(
                        "transcriptSegments",
                        "Combined transcript and diarized segments exceed the sidecar metadata size limit.",
                    )],
                    None,
                )
                .into());
            }
            if segments.is_empty() {
                patch = patch.without_custom_key("transcript_segments");
            } else {
                let val = serde_json::to_value(&segments).map_err(|_| {
                    to_invalid_input(
                        &[FieldError::new(
                            "transcriptSegments",
                            "Could not serialize transcript segments.",
                        )],
                        None,
                    )
                })?;
                let fv = serde_json::from_value::<FieldValue>(val).map_err(|_| {
                    to_invalid_input(
                        &[FieldError::new(
                            "transcriptSegments",
                            "Transcript segments contain unsupported metadata values.",
                        )],
                        None,
                    )
                })?;
                patch = patch.with_custom_entry("transcript_segments", fv);
            }
        }
    }

    let updated_meta = match state.media_service.update_meta(clean_path, patch).await {
        Ok(meta) => {
            state.invalidate_media_metadata_cache(Some(clean_path));
            meta
        }
        Err(err) => {
            let (status, message, code) = map_media_error_to_http(err)?;
            return Ok(cp_json_error(status, code, message));
        }
    };

    let public_url = state
        .media_service
        .disk()
        .public_url(clean_path)
        .await
        .unwrap_or_else(|_| format!("/assets/{clean_path}"));
    let item = AssetItem {
        path: clean_path.to_owned(),
        disk: state.media_service.disk_name().to_owned(),
        url: public_url,
        meta: Some(updated_meta),
    };
    let graph = state.content_store.load();
    let dto = build_asset_dto(&state, &graph, &item, cp_prefix);

    record_cp_audit(
        &user,
        "assets.meta.update",
        Some(dto.path.clone()),
        Some(format!(
            "Updated asset metadata for {} (focal {:.0}% · {:.0}%)",
            dto.filename, dto.focal_point.x, dto.focal_point.y
        )),
        None,
        item.meta.as_ref().and_then(|m| m.content_hash.clone()),
    )
    .await;

    state
        .auto_commit_media_if_enabled(
            &[dto.path.as_str()],
            "update",
            &dto.path,
            &stoke_git::GitAuthor::new(&user.name, &user.email),
        )
        .await;

    if wants_json_api(&request) {
        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "ok": true,
                "message": "Asset details saved.",
                "asset": dto,
            }),
        ));
    }

    session.flash("success", "Asset details saved.");
    Ok(Redirect::to(format!(
        "{cp_prefix}/assets?select={}",
        encode_url_path(&dto.path)
    ))
    .into_response())
}

/// `DELETE /cp/assets` — Deletes an asset and its sidecar `.meta/*.yaml` with fail-closed
/// backlink protection (`409 Conflict` when referenced unless `force: true`) (`T4.10`).
pub async fn destroy(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    session: Session,
    mut request: Request,
) -> laravel::Result<Response> {
    let config = state.content_store.config();
    let cp_prefix = config.brand.cp_prefix.trim_end_matches('/');
    let query = parse_query_map(&request);

    let payload: DeleteAssetPayload = if request.load_input().await.is_ok() {
        let bytes = request.content().map(|b| b.as_ref()).unwrap_or(&[]);
        if bytes.is_empty() {
            DeleteAssetPayload::default()
        } else {
            serde_json::from_slice(bytes).unwrap_or_default()
        }
    } else {
        DeleteAssetPayload::default()
    };

    let raw_path = if !payload.path.trim().is_empty() {
        payload.path
    } else {
        query.get("path").cloned().unwrap_or_default()
    };
    let force = payload.force || matches!(query.get("force").map(String::as_str), Some("true" | "1"));

    let trimmed_path = raw_path.trim().trim_start_matches('/');
    let clean_path = match normalize_asset_rel_path(trimmed_path) {
        Ok(norm)
            if !stoke_media::is_sidecar_path(&norm)
                && stoke_media::sidecar_path_for(&norm).is_ok() =>
        {
            norm
        }
        _ => {
            return Ok(json_no_store(
                StatusCode::BAD_REQUEST,
                json!({
                    "error": "invalid_path",
                    "message": "A valid asset path is required.",
                }),
            ));
        }
    };

    let graph = state.content_store.load();
    let backlinks =
        compute_asset_backlinks(&graph, state.media_service.disk_name(), &clean_path, cp_prefix);

    if !force && !backlinks.is_empty() {
        let count = backlinks.len();
        return Ok(json_no_store(
            StatusCode::CONFLICT,
            json!({
                "error": "asset_referenced",
                "message": format!(
                    "This asset is still used in {count} {}. Confirm deletion to remove it anyway.",
                    if count == 1 { "place" } else { "places" }
                ),
                "backlinkCount": count,
                "backlinks": backlinks,
            }),
        ));
    }

    if let Err(err) = state
        .media_service
        .delete(&clean_path, Some(&graph), force)
        .await
    {
        let (status, message, code) = map_media_error_to_http(err)?;
        return Ok(cp_json_error(status, code, message));
    }
    state.invalidate_assets_count_cache();
    {
        let asset_key = clean_path.clone();
        let now_ts = chrono_to_jiff(Utc::now()).unwrap_or_else(|_| laravel::now().timestamp());
        let _ = db::transaction(async move |_tx| {
            db::query!(
                "UPDATE ai_proposals SET status = 'rejected', decided_at = {now_ts}, updated_at = {now_ts} WHERE kind = 'alt_text' AND status = 'pending' AND target_key = {asset_key}"
            )
            .update()
            .await
        })
        .await;
    }

    record_cp_audit(
        &user,
        "assets.delete",
        Some(clean_path.clone()),
        Some(format!(
            "Deleted asset '{clean_path}'{}",
            if !backlinks.is_empty() {
                format!(" (forced with {} backlink(s))", backlinks.len())
            } else {
                String::new()
            }
        )),
        None,
        None,
    )
    .await;

    state
        .auto_commit_media_if_enabled(
            &[clean_path.as_str()],
            "delete",
            &clean_path,
            &stoke_git::GitAuthor::new(&user.name, &user.email),
        )
        .await;

    if wants_json_api(&request) {
        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "ok": true,
                "deleted": clean_path,
                "message": "Asset deleted.",
            }),
        ));
    }

    session.flash("success", "Asset deleted.");
    Ok(Redirect::to(format!("{cp_prefix}/assets")).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_upload_filename_strips_traversal_and_normalizes_names() {
        assert_eq!(
            sanitize_upload_filename("My Studio Photo (Final).JPG").unwrap(),
            "my-studio-photo-final.jpg"
        );
        assert_eq!(
            sanitize_upload_filename("../../etc/passwd.png").unwrap(),
            "passwd.png"
        );
        assert_eq!(
            sanitize_upload_filename(r"C:\Users\Admin\hero_image.WebP").unwrap(),
            "hero_image.webp"
        );
        assert!(sanitize_upload_filename("..").is_err());
        assert!(sanitize_upload_filename("").is_err());
        assert!(sanitize_upload_filename("bad\0name.png").is_err());
    }

    #[test]
    fn sanitize_folder_paths_rejects_traversal_and_meta_segments() {
        assert_eq!(sanitize_folder_rel_path("").unwrap(), "");
        assert_eq!(sanitize_folder_rel_path("images/2026/").unwrap(), "images/2026");
        assert!(sanitize_folder_rel_path("../secret").is_err());
        assert!(sanitize_folder_rel_path("images/.meta").is_err());
        assert!(sanitize_folder_rel_path("_private").is_err());
        assert!(sanitize_folder_rel_path("_PRIVATE/form-uploads").is_err());
        assert!(sanitize_folder_rel_path("images/_private").is_err());
        assert!(sanitize_folder_rel_path("images\\2026").is_err());
        assert!(sanitize_folder_name(".hidden").is_err());
        assert!(sanitize_folder_name("_private").is_err());
        assert!(sanitize_folder_name("_PRIVATE").is_err());
        assert!(sanitize_folder_name("valid-folder_2026").is_ok());
    }

    #[test]
    fn clamp_focal_percent_clamps_bounds_and_rejects_non_finite() {
        assert_eq!(clamp_focal_percent_to_normalized(50.0, 46.0).unwrap(), [0.5, 0.46]);
        assert_eq!(clamp_focal_percent_to_normalized(-20.0, 140.0).unwrap(), [0.0, 1.0]);
        assert!(clamp_focal_percent_to_normalized(f64::NAN, 50.0).is_err());
        assert!(clamp_focal_percent_to_normalized(50.0, f64::INFINITY).is_err());
    }
}
