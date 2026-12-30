//! Private & ephemeral visitor file upload storage for Stoke Forms (`T11.2`, `R11.1 §5.3`).
//!
//! ## Security Invariants
//! - All visitor uploads are stored strictly under `<workspace>/storage/app/private/form-uploads/`
//!   with owner-only `0o600` permissions on Unix (never under `public/`, never inside the CMS
//!   media library, and unconditionally excluded by `stoke-git`).
//! - File types are verified by magic-byte content sniffing + strict MIME-to-extension checks
//!   (including ZIP Central Directory structure inspection for OOXML `.docx`/`.xlsx`/`.pptx`).
//! - Executables (`MZ`, `\x7fELF`, Mach-O, `#!`), active HTML/SVG/XML/PHP/script documents (across
//!   the full UTF-8 buffer, never just a prefix), and dangerous extensions (`.html`, `.svg`, `.js`,
//!   `.bat`, `.ps1`, `.exe`, etc.) are unconditionally rejected.
//! - On-disk storage extensions are derived solely from the sniffed MIME type, never from untrusted
//!   client filenames.
//! - Blocking filesystem operations execute on Tokio's blocking pool (`spawn_blocking`).

use std::fs::{self, File};
use std::io::Read as _;
use std::path::{Path, PathBuf};

use chrono::{Duration, Utc};
use laravel::db;
use laravel::model::{create, update};
use sha2::{Digest as _, Sha256};
use stoke_core::fs::{SafePath, atomic_write_bytes_private};
use stoke_core::models::validate_form_handle;
use stoke_core::schema::FieldDefinition;
use thiserror::Error;
use ulid::Ulid;

use crate::compat::workflow::chrono_to_jiff;
use crate::models::{FormDelivery, FormSubmissionFile};

/// Workspace-relative root directory for private visitor form uploads.
pub const PRIVATE_FORM_UPLOADS_REL_ROOT: &str = "storage/app/private/form-uploads";

/// Subdirectory under [`PRIVATE_FORM_UPLOADS_REL_ROOT`] holding `ephemeral_email_only` attachments.
pub const EPHEMERAL_SUBDIR: &str = "_ephemeral";

/// Default per-file upload limit when `config.max_size_mb` is unset (10 MiB).
pub const DEFAULT_FORM_UPLOAD_MAX_BYTES: u64 = 10 * 1024 * 1024;

/// Absolute hard ceiling on any single form upload file (50 MiB).
pub const HARD_MAX_FORM_UPLOAD_BYTES: u64 = 50 * 1024 * 1024;

/// Lifetime before uncleaned ephemeral email attachments (and stale unbound uploads) are swept (24 hours).
pub const EPHEMERAL_TTL_HOURS: i64 = 24;

/// Storage lifecycle mode for a `FieldType::File` upload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormUploadStorageMode {
    /// Persisted privately in `storage/app/private/form-uploads/{form}/{YYYY-MM}/{file_id}.{ext}`.
    Private,
    /// Temporary attachment stored in `_ephemeral/` and deleted immediately after email delivery settles.
    EphemeralEmailOnly,
}

impl FormUploadStorageMode {
    /// Parses `config.storage_mode` from a Blueprint field definition.
    #[must_use]
    pub fn from_field(field: &FieldDefinition) -> Self {
        match field
            .config
            .get("storage_mode")
            .and_then(serde_json::Value::as_str)
        {
            Some("ephemeral_email_only") => Self::EphemeralEmailOnly,
            _ => Self::Private,
        }
    }

    /// Canonical database string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Private => "private",
            Self::EphemeralEmailOnly => "ephemeral_email_only",
        }
    }
}

/// Errors returned while validating, storing, reading, or deleting form uploads.
#[derive(Debug, Error)]
pub enum FormUploadError {
    /// Upload exceeded per-field or global size limit.
    #[error("file '{name}' ({size} bytes) exceeds maximum allowed size ({max_bytes} bytes)")]
    FileTooLarge {
        name: String,
        size: u64,
        max_bytes: u64,
    },

    /// Empty upload rejected.
    #[error("file '{name}' is empty")]
    EmptyFile { name: String },

    /// File magic bytes matched a dangerous format (executable, script, HTML, or SVG) or did not
    /// match an allowed extension/MIME type.
    #[error("file '{name}' rejected: {reason}")]
    DisallowedContent { name: String, reason: String },

    /// Path sandbox escape or invalid filename.
    #[error("unsafe upload path: {0}")]
    UnsafePath(String),

    /// Underlying filesystem I/O failure.
    #[error("upload storage I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// Database persistence failure.
    #[error("upload database error: {0}")]
    Database(String),
}

/// Validated metadata and stored file descriptor produced by [`FormUploadService::store_upload`].
#[derive(Debug, Clone)]
pub struct StoredFormUpload {
    pub record: FormSubmissionFile,
    pub field_handle: String,
}

const DANGEROUS_UPLOAD_EXTENSIONS: &[&str] = &[
    "html", "htm", "xhtml", "shtml", "mht", "mhtml", "svg", "svgz", "xml", "xsl", "xslt", "js",
    "mjs", "cjs", "jsx", "ts", "tsx", "php", "phtml", "phar", "bat", "cmd", "com", "ps1", "psm1",
    "vbs", "vbe", "hta", "exe", "dll", "msi", "scr", "sh", "bash", "zsh", "jar", "war", "jsp",
    "asp", "aspx", "swf",
];

fn is_dangerous_extension(ext: &str) -> bool {
    DANGEROUS_UPLOAD_EXTENSIONS.contains(&ext)
}

fn extension_compatible_with_mime(mime: &str, ext: Option<&str>) -> bool {
    let Some(ext) = ext else {
        return true;
    };
    if is_dangerous_extension(ext) {
        return false;
    }
    match mime {
        "application/pdf" => ext == "pdf",
        "image/png" => ext == "png",
        "image/jpeg" => matches!(ext, "jpg" | "jpeg" | "jpe"),
        "image/gif" => ext == "gif",
        "image/webp" => ext == "webp",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => ext == "docx",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => ext == "xlsx",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation" => ext == "pptx",
        "application/zip" => ext == "zip",
        "text/csv" => matches!(ext, "csv" | "tsv" | "txt"),
        "text/plain" => matches!(ext, "txt" | "text" | "log" | "md" | "markdown" | "csv" | "tsv"),
        _ => false,
    }
}

/// Verifies that a ZIP byte buffer contains `[Content_Types].xml` and the expected OOXML package
/// directory (`word/`, `xl/`, or `ppt/`) by walking the ZIP Central Directory.
fn verify_ooxml_zip_structure(bytes: &[u8], expected_dir_prefix: &str) -> bool {
    if bytes.len() < 22 {
        return false;
    }
    // Locate End of Central Directory record (`PK\x05\x06`) within the trailing 65,557 bytes.
    let search_start = bytes.len().saturating_sub(65_557);
    let mut eocd_pos = None;
    let mut idx = bytes.len() - 22;
    loop {
        if bytes[idx..idx + 4] == [0x50, 0x4B, 0x05, 0x06] {
            let comment_len = u16::from_le_bytes([bytes[idx + 20], bytes[idx + 21]]) as usize;
            if idx + 22 + comment_len == bytes.len() {
                eocd_pos = Some(idx);
                break;
            }
        }
        if idx == search_start {
            break;
        }
        idx -= 1;
    }
    let Some(eocd) = eocd_pos else {
        return false;
    };

    let cd_size = u32::from_le_bytes([
        bytes[eocd + 12],
        bytes[eocd + 13],
        bytes[eocd + 14],
        bytes[eocd + 15],
    ]) as usize;
    let cd_offset = u32::from_le_bytes([
        bytes[eocd + 16],
        bytes[eocd + 17],
        bytes[eocd + 18],
        bytes[eocd + 19],
    ]) as usize;

    let Some(cd_end) = cd_offset.checked_add(cd_size) else {
        return false;
    };
    if cd_end > eocd || cd_end > bytes.len() {
        return false;
    }

    let mut pos = cd_offset;
    let mut entries = 0usize;
    let mut has_content_types = false;
    let mut has_expected_dir = false;

    while pos + 46 <= cd_end && entries < 4_096 {
        if bytes[pos..pos + 4] != [0x50, 0x4B, 0x01, 0x02] {
            return false;
        }
        let name_len = u16::from_le_bytes([bytes[pos + 28], bytes[pos + 29]]) as usize;
        let extra_len = u16::from_le_bytes([bytes[pos + 30], bytes[pos + 31]]) as usize;
        let comment_len = u16::from_le_bytes([bytes[pos + 32], bytes[pos + 33]]) as usize;
        let Some(name_end) = pos.checked_add(46).and_then(|p| p.checked_add(name_len)) else {
            return false;
        };
        if name_end > cd_end {
            return false;
        }
        if let Ok(name) = std::str::from_utf8(&bytes[pos + 46..name_end]) {
            if name == "[Content_Types].xml" {
                has_content_types = true;
            } else if name.starts_with(expected_dir_prefix) {
                has_expected_dir = true;
            }
            if has_content_types && has_expected_dir {
                return true;
            }
        }
        let Some(next_pos) = name_end
            .checked_add(extra_len)
            .and_then(|p| p.checked_add(comment_len))
        else {
            return false;
        };
        pos = next_pos;
        entries += 1;
    }

    has_content_types && has_expected_dir
}

/// Pure-Rust magic-byte MIME sniffer for untrusted visitor uploads.
///
/// Unconditionally rejects dangerous extensions, native executables (`MZ`, `\x7fELF`, Mach-O, `#!`),
/// HTML/XML/SVG/PHP/script documents across the ENTIRE text buffer, mismatched MIME/extensions, and
/// spoofed OOXML archives lacking `[Content_Types].xml` + expected package directory.
pub fn sniff_safe_upload_mime(
    bytes: &[u8],
    sanitized_ext: Option<&str>,
) -> Result<&'static str, String> {
    if bytes.is_empty() {
        return Err("file is empty".to_owned());
    }

    if let Some(ext) = sanitized_ext
        && is_dangerous_extension(ext)
    {
        return Err(format!("file extension '.{ext}' is not permitted"));
    }

    // 1. Unconditionally block native executables and shell scripts.
    if bytes.starts_with(b"MZ") {
        return Err("executable binaries (PE/MZ) are not permitted".to_owned());
    }
    if bytes.starts_with(b"\x7fELF") {
        return Err("executable binaries (ELF) are not permitted".to_owned());
    }
    if bytes.len() >= 4
        && matches!(
            &bytes[..4],
            [0xFE, 0xED, 0xFA, 0xCE]
                | [0xFE, 0xED, 0xFA, 0xCF]
                | [0xCE, 0xFA, 0xED, 0xFE]
                | [0xCF, 0xFA, 0xED, 0xFE]
                | [0xCA, 0xFE, 0xBA, 0xBE]
                | [0xBE, 0xBA, 0xFE, 0xCA]
        )
    {
        return Err("executable binaries (Mach-O/Java class) are not permitted".to_owned());
    }
    if bytes.starts_with(b"#!") {
        return Err("executable scripts (#!) are not permitted".to_owned());
    }

    // 2. Sniff known safe binary formats by magic bytes.
    let detected = if bytes.starts_with(b"%PDF-") {
        Some("application/pdf")
    } else if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some("image/png")
    } else if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else if bytes.len() >= 4
        && (bytes.starts_with(&[0x50, 0x4B, 0x03, 0x04])
            || bytes.starts_with(&[0x50, 0x4B, 0x05, 0x06]))
    {
        match sanitized_ext {
            Some("docx") => {
                if !verify_ooxml_zip_structure(bytes, "word/") {
                    return Err("invalid DOCX archive structure".to_owned());
                }
                Some("application/vnd.openxmlformats-officedocument.wordprocessingml.document")
            }
            Some("xlsx") => {
                if !verify_ooxml_zip_structure(bytes, "xl/") {
                    return Err("invalid XLSX archive structure".to_owned());
                }
                Some("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet")
            }
            Some("pptx") => {
                if !verify_ooxml_zip_structure(bytes, "ppt/") {
                    return Err("invalid PPTX archive structure".to_owned());
                }
                Some("application/vnd.openxmlformats-officedocument.presentationml.presentation")
            }
            _ => Some("application/zip"),
        }
    } else {
        None
    };

    if let Some(mime) = detected {
        if !extension_compatible_with_mime(mime, sanitized_ext) {
            return Err(format!(
                "file extension does not match detected MIME type '{mime}'"
            ));
        }
        return Ok(mime);
    }

    // 3. Reject HTML, SVG, XML, and server-side script probes across the ENTIRE UTF-8 text buffer.
    if !bytes.contains(&0)
        && let Ok(text) = std::str::from_utf8(bytes)
    {
        let lower = text.to_ascii_lowercase();
        let trimmed = lower.trim_start_matches('\u{feff}').trim_start();
        for forbidden_prefix in [
            "<svg",
            "<!doctype",
            "<html",
            "<head",
            "<body",
            "<script",
            "<iframe",
            "<object",
            "<embed",
            "<meta",
            "<style",
            "<link",
            "<form",
            "<base",
            "<math",
            "<img",
            "<?php",
            "<?xml",
        ] {
            if trimmed.starts_with(forbidden_prefix) {
                return Err(
                    "HTML, SVG, XML, and active script documents are not permitted in form uploads"
                        .to_owned(),
                );
            }
        }
        for forbidden_anywhere in [
            "<script",
            "<svg",
            "<iframe",
            "<object",
            "<embed",
            "<html",
            "<!doctype html",
            "<?php",
            "onerror=",
            "onload=",
            "javascript:",
        ] {
            if lower.contains(forbidden_anywhere) {
                return Err(
                    "HTML, SVG, XML, and active script documents are not permitted in form uploads"
                        .to_owned(),
                );
            }
        }
        let mime = match sanitized_ext {
            Some("csv") => "text/csv",
            _ => "text/plain",
        };
        if !extension_compatible_with_mime(mime, sanitized_ext) {
            return Err(format!(
                "file extension is not compatible with detected MIME type '{mime}'"
            ));
        }
        return Ok(mime);
    }

    Err("unrecognized or unsupported binary file format".to_owned())
}

/// Sanitizes an untrusted client filename into a safe ASCII/UTF-8 basename (<= 200 chars)
/// stripped of path separators, leading dots, quotes, and control characters.
#[must_use]
pub fn sanitize_original_filename(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("upload").trim();
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '"' | '\'' | '/' | '\\' | '\0'))
        .take(200)
        .collect();
    let trimmed = cleaned.trim_start_matches('.').trim();
    if trimmed.is_empty() {
        "upload.bin".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Extracts a normalized lowercase ASCII extension from a filename (`"pdf"`, `"png"`, etc.).
#[must_use]
pub fn extract_safe_extension(filename: &str) -> Option<String> {
    let ext = Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())?
        .trim()
        .to_ascii_lowercase();
    if !ext.is_empty()
        && ext.len() <= 12
        && ext.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        Some(ext)
    } else {
        None
    }
}

fn default_extension_for_mime(mime: &str) -> &'static str {
    match mime {
        "application/pdf" => "pdf",
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => "docx",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => "xlsx",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation" => "pptx",
        "application/zip" => "zip",
        "text/csv" => "csv",
        _ => "txt",
    }
}

fn mime_matches_pattern(mime: &str, pattern: &str) -> bool {
    let pat = pattern.trim().to_ascii_lowercase();
    let actual = mime.trim().to_ascii_lowercase();
    if pat == actual {
        return true;
    }
    if let Some(prefix) = pat.strip_suffix("/*") {
        return actual
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/'));
    }
    false
}

fn parse_field_max_upload_bytes(field: &FieldDefinition) -> u64 {
    let Some(raw) = field.config.get("max_size_mb") else {
        return DEFAULT_FORM_UPLOAD_MAX_BYTES;
    };
    let bytes = if let Some(u) = raw.as_u64() {
        u.saturating_mul(1024 * 1024)
    } else if let Some(f) = raw.as_f64()
        && f.is_finite()
        && f > 0.0
    {
        ((f.min(50.0)) * (1024.0 * 1024.0)).round() as u64
    } else {
        DEFAULT_FORM_UPLOAD_MAX_BYTES
    };
    bytes.clamp(1, HARD_MAX_FORM_UPLOAD_BYTES)
}

fn ensure_private_root_sync(workspace_root: &Path) -> Result<SafePath, FormUploadError> {
    let root = SafePath::resolve(workspace_root, PRIVATE_FORM_UPLOADS_REL_ROOT)
        .map_err(|e| FormUploadError::UnsafePath(e.to_string()))?;
    fs::create_dir_all(root.as_path())?;
    SafePath::resolve(workspace_root, PRIVATE_FORM_UPLOADS_REL_ROOT)
        .map_err(|e| FormUploadError::UnsafePath(e.to_string()))
}

fn resolve_stored_file_sync(
    workspace_root: &Path,
    rel_inside_uploads: &str,
) -> Result<SafePath, FormUploadError> {
    let private_root = ensure_private_root_sync(workspace_root)?;
    SafePath::resolve(private_root.as_path(), rel_inside_uploads)
        .map_err(|e| FormUploadError::UnsafePath(e.to_string()))
}

/// Private and ephemeral upload storage service anchored at a workspace root.
#[derive(Debug, Clone)]
pub struct FormUploadService {
    workspace_root: PathBuf,
}

impl FormUploadService {
    /// Creates a [`FormUploadService`] rooted at `workspace_root`.
    #[must_use]
    pub fn new(workspace_root: impl Into<PathBuf>) -> Self {
        Self {
            workspace_root: workspace_root.into(),
        }
    }

    /// Resolves and ensures the private upload base directory exists inside the workspace.
    pub fn ensure_private_root(&self) -> Result<SafePath, FormUploadError> {
        ensure_private_root_sync(&self.workspace_root)
    }

    /// Resolves a stored file's path strictly confined inside `storage/app/private/form-uploads/`.
    pub fn resolve_stored_file(&self, rel_inside_uploads: &str) -> Result<SafePath, FormUploadError> {
        resolve_stored_file_sync(&self.workspace_root, rel_inside_uploads)
    }

    /// Validates raw uploaded bytes against `field` constraints (size, magic-byte MIME, allowed
    /// extensions, allowed MIME types), writes them atomically with `0o600` permissions on a
    /// blocking worker, and inserts a [`FormSubmissionFile`] row inside a SQL transaction.
    pub async fn store_upload(
        &self,
        form_handle: &str,
        field: &FieldDefinition,
        original_name: &str,
        bytes: &[u8],
        submission_db_id: Option<i64>,
    ) -> Result<StoredFormUpload, FormUploadError> {
        validate_form_handle(form_handle)
            .map_err(|e| FormUploadError::UnsafePath(e.to_string()))?;
        let safe_name = sanitize_original_filename(original_name);
        if bytes.is_empty() {
            return Err(FormUploadError::EmptyFile { name: safe_name });
        }

        let field_max_bytes = parse_field_max_upload_bytes(field);
        let size_bytes = bytes.len() as u64;
        if size_bytes > field_max_bytes {
            return Err(FormUploadError::FileTooLarge {
                name: safe_name,
                size: size_bytes,
                max_bytes: field_max_bytes,
            });
        }

        let ext = extract_safe_extension(&safe_name);
        let sniffed_mime = sniff_safe_upload_mime(bytes, ext.as_deref()).map_err(|reason| {
            FormUploadError::DisallowedContent {
                name: safe_name.clone(),
                reason,
            }
        })?;

        // Enforce field-level extension allowlist when configured.
        if let Some(allowed_exts) = field
            .config
            .get("allowed_extensions")
            .and_then(serde_json::Value::as_array)
        {
            let normalized: Vec<String> = allowed_exts
                .iter()
                .filter_map(|v| v.as_str())
                .map(|s| s.trim().trim_start_matches('.').to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect();
            if !normalized.is_empty()
                && !ext
                    .as_deref()
                    .is_some_and(|actual| normalized.iter().any(|allowed| allowed == actual))
            {
                return Err(FormUploadError::DisallowedContent {
                    name: safe_name,
                    reason: format!(
                        "file extension is not in allowed list [{}]",
                        normalized.join(", ")
                    ),
                });
            }
        }

        // Enforce field-level MIME allowlist (`config.allowed_mimes` + `ValidationRule::AllowedMimeTypes`).
        let mut allowed_mimes: Vec<String> = field
            .config
            .get("allowed_mimes")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str())
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        for rule in &field.validate {
            if let stoke_core::schema::ValidationRule::AllowedMimeTypes { types } = rule {
                for t in types {
                    let norm = t.trim().to_ascii_lowercase();
                    if !norm.is_empty() && !allowed_mimes.contains(&norm) {
                        allowed_mimes.push(norm);
                    }
                }
            }
        }
        if !allowed_mimes.is_empty()
            && !allowed_mimes
                .iter()
                .any(|pat| mime_matches_pattern(sniffed_mime, pat))
        {
            return Err(FormUploadError::DisallowedContent {
                name: safe_name,
                reason: format!(
                    "detected MIME type '{sniffed_mime}' is not allowed (permitted: [{}])",
                    allowed_mimes.join(", ")
                ),
            });
        }

        let storage_mode = FormUploadStorageMode::from_field(field);
        let file_id = format!("fil_{}", Ulid::generate());
        // Always derive on-disk extension strictly from sniffed MIME type (never untrusted client ext).
        let file_ext = default_extension_for_mime(sniffed_mime);
        let now = Utc::now();
        let rel_inside_uploads = match storage_mode {
            FormUploadStorageMode::Private => {
                let ym = now.format("%Y-%m");
                format!("{form_handle}/{ym}/{file_id}.{file_ext}")
            }
            FormUploadStorageMode::EphemeralEmailOnly => {
                format!("{EPHEMERAL_SUBDIR}/{file_id}.{file_ext}")
            }
        };

        let sha256_hex = hex::encode(Sha256::digest(bytes));
        let write_bytes = bytes.to_vec();
        let root_clone = self.workspace_root.clone();
        let rel_for_write = rel_inside_uploads.clone();
        let target_safe = tokio::task::spawn_blocking(move || -> Result<SafePath, FormUploadError> {
            let safe = resolve_stored_file_sync(&root_clone, &rel_for_write)?;
            atomic_write_bytes_private(safe.as_path(), &write_bytes)
                .map_err(|e| FormUploadError::Io(std::io::Error::other(e.to_string())))?;
            Ok(safe)
        })
        .await
        .map_err(|e| FormUploadError::Io(std::io::Error::other(e.to_string())))??;

        let ephemeral_expires_at = match storage_mode {
            FormUploadStorageMode::EphemeralEmailOnly => {
                Some(chrono_to_jiff(now + Duration::hours(EPHEMERAL_TTL_HOURS))
                    .map_err(|e| FormUploadError::Database(e.to_string()))?)
            }
            FormUploadStorageMode::Private => None,
        };

        let form_handle_owned = form_handle.to_owned();
        let field_handle_owned = field.handle.clone();
        let safe_name_clone = safe_name.clone();
        let rel_clone = rel_inside_uploads.clone();
        let mime_owned = sniffed_mime.to_owned();
        let size_i64 = i64::try_from(size_bytes).unwrap_or(i64::MAX);
        let mode_str = storage_mode.as_str().to_owned();

        let tx_res = db::transaction(async move |_tx| {
            create!(FormSubmissionFile {
                file_id: file_id,
                submission_id: submission_db_id,
                form_handle: form_handle_owned,
                field_handle: field_handle_owned,
                original_name: safe_name_clone,
                stored_path: rel_clone,
                mime_type: mime_owned,
                size_bytes: size_i64,
                sha256: sha256_hex,
                storage_mode: mode_str,
                ephemeral_expires_at: ephemeral_expires_at,
            })
            .await
        })
        .await;

        let record = match tx_res {
            Ok(r) => r,
            Err(e) => {
                let rollback_path = target_safe.as_path().to_path_buf();
                let _ = tokio::task::spawn_blocking(move || fs::remove_file(rollback_path)).await;
                return Err(FormUploadError::Database(e.to_string()));
            }
        };

        Ok(StoredFormUpload {
            record,
            field_handle: field.handle.clone(),
        })
    }

    /// Reads raw bytes of a stored private/ephemeral upload within `max_bytes` using `SafePath`
    /// on a blocking worker thread.
    pub async fn read_upload_bytes(
        &self,
        file: &FormSubmissionFile,
        max_bytes: u64,
    ) -> Result<Vec<u8>, FormUploadError> {
        let root_clone = self.workspace_root.clone();
        let rel_clone = file.stored_path.clone();
        let name = file.original_name.clone();

        tokio::task::spawn_blocking(move || {
            let safe_path = resolve_stored_file_sync(&root_clone, &rel_clone)?;
            let f = File::open(safe_path.as_path())?;
            let mut buf = Vec::new();
            let limit = max_bytes.saturating_add(1);
            f.take(limit).read_to_end(&mut buf)?;
            if buf.len() as u64 > max_bytes {
                return Err(FormUploadError::FileTooLarge {
                    name,
                    size: buf.len() as u64,
                    max_bytes,
                });
            }
            Ok(buf)
        })
        .await
        .map_err(|e| FormUploadError::Io(std::io::Error::other(e.to_string())))?
    }

    /// Removes only the physical file at `rel_inside_uploads` (ignoring `NotFound`) on a blocking
    /// worker thread, used after a DB transaction has already deleted the parent row.
    pub async fn remove_physical_file_only(
        &self,
        rel_inside_uploads: &str,
    ) -> Result<bool, FormUploadError> {
        let root_clone = self.workspace_root.clone();
        let rel_clone = rel_inside_uploads.to_owned();
        tokio::task::spawn_blocking(move || {
            let safe_path = resolve_stored_file_sync(&root_clone, &rel_clone)?;
            match fs::remove_file(safe_path.as_path()) {
                Ok(()) => Ok(true),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
                Err(err) => Err(FormUploadError::Io(err)),
            }
        })
        .await
        .map_err(|e| FormUploadError::Io(std::io::Error::other(e.to_string())))?
    }

    /// Deletes a single upload file from private storage (ignoring `NotFound`) and stamps `deleted_at`.
    pub async fn delete_upload_file(
        &self,
        file: &FormSubmissionFile,
    ) -> Result<bool, FormUploadError> {
        let removed_disk = self.remove_physical_file_only(&file.stored_path).await?;

        let mut row = file.clone();
        if row.deleted_at.is_none() {
            let now = laravel::now().timestamp();
            db::transaction(async move |_tx| {
                update!(row { deleted_at: now }).await?;
                Ok(())
            })
            .await
            .map_err(|e| FormUploadError::Database(e.to_string()))?;
        }
        Ok(removed_disk)
    }

    /// Rolls back an unbound upload (e.g. when a submission fails validation/cap before commit):
    /// removes both the physical file on disk and the unbound `form_submission_files` DB row.
    pub async fn rollback_unbound_upload(
        &self,
        file: &FormSubmissionFile,
    ) -> Result<(), FormUploadError> {
        let _ = self.remove_physical_file_only(&file.stored_path).await;
        let file_id = file.file_id.clone();
        db::transaction(async move |_tx| {
            let _ = FormSubmissionFile::query()
                .filter(
                    FormSubmissionFile::file_id.eq(file_id.as_str())
                        & FormSubmissionFile::submission_id.is_null(),
                )
                .delete()
                .await?;
            Ok(())
        })
        .await
        .map_err(|e| FormUploadError::Database(e.to_string()))
    }

    /// Removes physical files for all uploads linked to `submission_db_id`.
    pub async fn delete_files_for_submission(
        &self,
        submission_db_id: i64,
    ) -> Result<u64, FormUploadError> {
        let files = FormSubmissionFile::query()
            .filter(FormSubmissionFile::submission_id.eq(submission_db_id))
            .get()
            .await
            .map_err(|e| FormUploadError::Database(e.to_string()))?;
        let mut deleted = 0u64;
        for file in &files {
            if self.delete_upload_file(file).await? {
                deleted += 1;
            }
        }
        Ok(deleted)
    }

    /// Deletes `ephemeral_email_only` uploads once all email deliveries for `submission_db_id`
    /// have settled out of `"pending"`.
    pub async fn cleanup_ephemeral_if_settled(
        &self,
        submission_db_id: Option<i64>,
        explicit_file_ids: &[String],
    ) -> Result<u64, FormUploadError> {
        self.cleanup_ephemeral_if_settled_with_batch(submission_db_id, None, explicit_file_ids)
            .await
    }

    /// Deletes `ephemeral_email_only` uploads once all sibling email deliveries (stored via
    /// `submission_db_id` OR pass-through via `passthrough_submission_id` batch key prefix) have
    /// settled out of `"pending"`.
    pub async fn cleanup_ephemeral_if_settled_with_batch(
        &self,
        submission_db_id: Option<i64>,
        passthrough_submission_id: Option<&str>,
        explicit_file_ids: &[String],
    ) -> Result<u64, FormUploadError> {
        if let Some(sub_id) = submission_db_id {
            let pending_emails = FormDelivery::query()
                .filter(
                    FormDelivery::submission_id.eq(sub_id)
                        & FormDelivery::channel.eq("email")
                        & FormDelivery::status.eq("pending"),
                )
                .count()
                .await
                .map_err(|e| FormUploadError::Database(e.to_string()))?;
            if pending_emails > 0 {
                return Ok(0);
            }

            let files = FormSubmissionFile::query()
                .filter(
                    FormSubmissionFile::submission_id.eq(sub_id)
                        & FormSubmissionFile::storage_mode.eq("ephemeral_email_only")
                        & FormSubmissionFile::deleted_at.is_null(),
                )
                .get()
                .await
                .map_err(|e| FormUploadError::Database(e.to_string()))?;
            let mut cleaned = 0u64;
            for file in &files {
                let _ = self.delete_upload_file(file).await?;
                cleaned += 1;
            }
            return Ok(cleaned);
        }

        // For pass-through (`store: false`) submissions, wait until all sibling email deliveries
        // carrying `idempotency_key` prefix `passthrough:{sub_id}:email:` have settled.
        if let Some(pt_sub_id) = passthrough_submission_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let prefix = format!("passthrough:{pt_sub_id}:email:");
            let pending_emails = FormDelivery::query()
                .filter(
                    FormDelivery::submission_id.is_null()
                        & FormDelivery::channel.eq("email")
                        & FormDelivery::status.eq("pending")
                        & FormDelivery::idempotency_key.starts_with(prefix.as_str()),
                )
                .count()
                .await
                .map_err(|e| FormUploadError::Database(e.to_string()))?;
            if pending_emails > 0 {
                return Ok(0);
            }
        }

        let mut cleaned = 0u64;
        for file_id in explicit_file_ids {
            if let Some(file) = FormSubmissionFile::query()
                .filter(
                    FormSubmissionFile::file_id.eq(file_id.as_str())
                        & FormSubmissionFile::storage_mode.eq("ephemeral_email_only")
                        & FormSubmissionFile::deleted_at.is_null(),
                )
                .first()
                .await
                .map_err(|e| FormUploadError::Database(e.to_string()))?
            {
                let _ = self.delete_upload_file(&file).await?;
                cleaned += 1;
            }
        }
        Ok(cleaned)
    }

    /// Sweeps expired or orphaned `ephemeral_email_only` uploads past `ephemeral_expires_at`.
    pub async fn prune_expired_ephemeral(&self, dry_run: bool) -> Result<u64, FormUploadError> {
        self.prune_expired_ephemeral_for_form(None, dry_run).await
    }

    /// Sweeps expired `ephemeral_email_only` uploads, optionally restricted to `form_handle_filter`.
    pub async fn prune_expired_ephemeral_for_form(
        &self,
        form_handle_filter: Option<&str>,
        dry_run: bool,
    ) -> Result<u64, FormUploadError> {
        let conn = db::default_connection().map_err(|e| FormUploadError::Database(e.to_string()))?;
        if !conn
            .schema()
            .has_table("form_submission_files")
            .await
            .map_err(|e| FormUploadError::Database(e.to_string()))?
        {
            return Ok(0);
        }
        let cutoff = laravel::now().timestamp();
        let mut q = FormSubmissionFile::query().filter(
            FormSubmissionFile::storage_mode.eq("ephemeral_email_only")
                & FormSubmissionFile::deleted_at.is_null()
                & FormSubmissionFile::ephemeral_expires_at.le(cutoff),
        );
        if let Some(handle) = form_handle_filter {
            q = q.filter(FormSubmissionFile::form_handle.eq(handle));
        }
        let expired = q
            .get()
            .await
            .map_err(|e| FormUploadError::Database(e.to_string()))?;

        if dry_run {
            return Ok(expired.len() as u64);
        }

        let mut pruned = 0u64;
        for file in &expired {
            let _ = self.delete_upload_file(file).await?;
            pruned += 1;
        }
        Ok(pruned)
    }

    /// Sweeps stale unbound `private` uploads (`submission_id IS NULL` and older than 24 hours)
    /// left behind if a request crashed between file storage and submission creation.
    pub async fn prune_orphaned_unbound_files(
        &self,
        form_handle_filter: Option<&str>,
        dry_run: bool,
    ) -> Result<u64, FormUploadError> {
        let conn = db::default_connection().map_err(|e| FormUploadError::Database(e.to_string()))?;
        if !conn
            .schema()
            .has_table("form_submission_files")
            .await
            .map_err(|e| FormUploadError::Database(e.to_string()))?
        {
            return Ok(0);
        }
        let cutoff = chrono_to_jiff(Utc::now() - Duration::hours(EPHEMERAL_TTL_HOURS))
            .map_err(|e| FormUploadError::Database(e.to_string()))?;
        let mut q = FormSubmissionFile::query().filter(
            FormSubmissionFile::submission_id.is_null()
                & FormSubmissionFile::storage_mode.eq("private")
                & FormSubmissionFile::created_at.lt(cutoff),
        );
        if let Some(handle) = form_handle_filter {
            q = q.filter(FormSubmissionFile::form_handle.eq(handle));
        }
        let orphans = q
            .get()
            .await
            .map_err(|e| FormUploadError::Database(e.to_string()))?;

        if dry_run {
            return Ok(orphans.len() as u64);
        }

        let mut pruned = 0u64;
        for file in &orphans {
            let _ = self.rollback_unbound_upload(file).await;
            pruned += 1;
        }
        Ok(pruned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a minimal valid uncompressed ZIP containing the given file names in its Central Directory.
    fn build_minimal_zip(names: &[&str]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut cd_entries: Vec<(u32, &[u8])> = Vec::new();

        for name in names {
            let local_offset = out.len() as u32;
            let name_bytes = name.as_bytes();
            cd_entries.push((local_offset, name_bytes));
            out.extend_from_slice(&[0x50, 0x4B, 0x03, 0x04]); // Local file header signature
            out.extend_from_slice(&20u16.to_le_bytes()); // version needed
            out.extend_from_slice(&0u16.to_le_bytes()); // flags
            out.extend_from_slice(&0u16.to_le_bytes()); // compression (stored)
            out.extend_from_slice(&0u16.to_le_bytes()); // mod time
            out.extend_from_slice(&0u16.to_le_bytes()); // mod date
            out.extend_from_slice(&0u32.to_le_bytes()); // crc32
            out.extend_from_slice(&0u32.to_le_bytes()); // compressed size
            out.extend_from_slice(&0u32.to_le_bytes()); // uncompressed size
            out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // extra len
            out.extend_from_slice(name_bytes);
        }

        let cd_offset = out.len() as u32;
        for (local_offset, name_bytes) in &cd_entries {
            out.extend_from_slice(&[0x50, 0x4B, 0x01, 0x02]); // Central directory signature
            out.extend_from_slice(&20u16.to_le_bytes()); // version made by
            out.extend_from_slice(&20u16.to_le_bytes()); // version needed
            out.extend_from_slice(&0u16.to_le_bytes()); // flags
            out.extend_from_slice(&0u16.to_le_bytes()); // compression
            out.extend_from_slice(&0u16.to_le_bytes()); // mod time
            out.extend_from_slice(&0u16.to_le_bytes()); // mod date
            out.extend_from_slice(&0u32.to_le_bytes()); // crc32
            out.extend_from_slice(&0u32.to_le_bytes()); // compressed size
            out.extend_from_slice(&0u32.to_le_bytes()); // uncompressed size
            out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // extra len
            out.extend_from_slice(&0u16.to_le_bytes()); // comment len
            out.extend_from_slice(&0u16.to_le_bytes()); // disk number
            out.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
            out.extend_from_slice(&0u32.to_le_bytes()); // external attrs
            out.extend_from_slice(&local_offset.to_le_bytes());
            out.extend_from_slice(name_bytes);
        }
        let cd_size = (out.len() as u32) - cd_offset;

        // End of Central Directory (EOCD)
        out.extend_from_slice(&[0x50, 0x4B, 0x05, 0x06]);
        out.extend_from_slice(&0u16.to_le_bytes()); // disk
        out.extend_from_slice(&0u16.to_le_bytes()); // cd disk
        out.extend_from_slice(&(cd_entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(cd_entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // comment len
        out
    }

    #[test]
    fn sniff_rejects_active_html_and_spoofed_ooxml_zips_and_accepts_valid_docx() {
        assert!(sniff_safe_upload_mime(b"<img src=x onerror=alert(1)>", Some("txt")).is_err());
        assert!(
            sniff_safe_upload_mime(b"name,bio\nalice,<svg onload=alert(1)>", Some("csv")).is_err()
        );
        // Active payload past the old 4 KiB window must still be caught!
        let mut padded_xss = vec![b'a'; 6000];
        padded_xss.extend_from_slice(b"\n<script>alert(1)</script>");
        assert!(sniff_safe_upload_mime(&padded_xss, Some("txt")).is_err());

        // Spoofed ZIP lacking OOXML Central Directory structure -> rejected as `.docx`.
        let fake_zip = build_minimal_zip(&["payload.txt"]);
        assert!(sniff_safe_upload_mime(&fake_zip, Some("docx")).is_err());

        // Valid OOXML ZIP with `[Content_Types].xml` + `word/document.xml` -> accepted!
        let valid_docx = build_minimal_zip(&["[Content_Types].xml", "word/document.xml"]);
        assert_eq!(
            sniff_safe_upload_mime(&valid_docx, Some("docx")).unwrap(),
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
        );
    }
}
