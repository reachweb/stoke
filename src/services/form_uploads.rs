//! Private & ephemeral visitor file upload storage for Stoke Forms (`T11.2`, `R11.1 §5.3`).
//!
//! ## Security Invariants
//! - All visitor uploads are stored strictly under `<workspace>/storage/app/private/form-uploads/`
//!   (never under `public/`, never inside the CMS media library, and unconditionally excluded by
//!   `stoke-git`).
//! - File types are verified by magic-byte content sniffing rather than trusting browser
//!   `Content-Type` headers or file extensions.
//! - Executables (`MZ`, `\x7fELF`, Mach-O, `#!`), HTML/PHP/script documents, and raw SVG files
//!   are unconditionally rejected to prevent stored XSS and polyglot attacks.
//! - `ephemeral_email_only` uploads live under `_ephemeral/` with an expiration timestamp and are
//!   deleted immediately once all queued Connect email deliveries settle (with orphan sweeping in
//!   `stoke maintenance:prune`).

use std::fs::{self, File};
use std::io::Read as _;
use std::path::{Path, PathBuf};

use chrono::{Duration, Utc};
use laravel::db;
use laravel::model::{create, update};
use sha2::{Digest as _, Sha256};
use stoke_core::fs::{SafePath, atomic_write_bytes};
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

/// Lifetime before uncleaned ephemeral email attachments are swept as orphans (24 hours).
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

/// Pure-Rust magic-byte MIME sniffer for untrusted visitor uploads.
///
/// Unconditionally rejects executables (`MZ`, `\x7fELF`, Mach-O, `#!`), HTML/XML/PHP/script
/// payloads, and SVG images, and verifies extension consistency for OOXML archives.
pub fn sniff_safe_upload_mime(
    bytes: &[u8],
    sanitized_ext: Option<&str>,
) -> Result<&'static str, String> {
    if bytes.is_empty() {
        return Err("file is empty".to_owned());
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
    if bytes.starts_with(b"%PDF-") {
        return Ok("application/pdf");
    }
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Ok("image/png");
    }
    if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        return Ok("image/jpeg");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Ok("image/gif");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Ok("image/webp");
    }
    if bytes.len() >= 4
        && (bytes.starts_with(&[0x50, 0x4B, 0x03, 0x04])
            || bytes.starts_with(&[0x50, 0x4B, 0x05, 0x06]))
    {
        return Ok(match sanitized_ext {
            Some("docx") => {
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
            }
            Some("xlsx") => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            Some("pptx") => {
                "application/vnd.openxmlformats-officedocument.presentationml.presentation"
            }
            _ => "application/zip",
        });
    }

    // 3. Reject HTML, SVG, XML, and server-side script probes even in text-like uploads.
    let probe_len = bytes.len().min(65_536);
    if !bytes[..probe_len].contains(&0)
        && let Ok(text) = std::str::from_utf8(bytes)
    {
        let lower_prefix = text[..text.floor_char_boundary(probe_len)].to_ascii_lowercase();
        let trimmed = lower_prefix.trim_start_matches('\u{feff}').trim_start();
        for forbidden in [
            "<svg",
            "<!doctype html",
            "<html",
            "<script",
            "<iframe",
            "<object",
            "<embed",
            "<?php",
            "<?xml",
        ] {
            if trimmed.starts_with(forbidden)
                || lower_prefix.contains("<script")
                || lower_prefix.contains("<svg")
                || lower_prefix.contains("<?php")
            {
                return Err(
                    "HTML, SVG, XML, and active script documents are not permitted in form uploads"
                        .to_owned(),
                );
            }
        }
        return Ok(match sanitized_ext {
            Some("csv") => "text/csv",
            _ => "text/plain",
        });
    }

    Err("unrecognized or unsupported binary file format".to_owned())
}

/// Sanitizes an untrusted client filename into a safe ASCII/UTF-8 basename (<= 200 chars)
/// stripped of path separators, leading dots, quotes, and control characters.
#[must_use]
pub fn sanitize_original_filename(raw: &str) -> String {
    let base = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("upload")
        .trim();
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
        let root = SafePath::resolve(&self.workspace_root, PRIVATE_FORM_UPLOADS_REL_ROOT)
            .map_err(|e| FormUploadError::UnsafePath(e.to_string()))?;
        fs::create_dir_all(root.as_path())?;
        SafePath::resolve(&self.workspace_root, PRIVATE_FORM_UPLOADS_REL_ROOT)
            .map_err(|e| FormUploadError::UnsafePath(e.to_string()))
    }

    /// Resolves a stored file's path strictly confined inside `storage/app/private/form-uploads/`.
    pub fn resolve_stored_file(&self, rel_inside_uploads: &str) -> Result<SafePath, FormUploadError> {
        let private_root = self.ensure_private_root()?;
        SafePath::resolve(private_root.as_path(), rel_inside_uploads)
            .map_err(|e| FormUploadError::UnsafePath(e.to_string()))
    }

    /// Validates raw uploaded bytes against `field` constraints (size, magic-byte MIME, allowed
    /// extensions, allowed MIME types), writes them atomically to private or ephemeral storage,
    /// and inserts a [`FormSubmissionFile`] row inside a SQL transaction.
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

        let field_max_bytes = field
            .config
            .get("max_size_mb")
            .and_then(serde_json::Value::as_u64)
            .map(|mb| mb.saturating_mul(1024 * 1024))
            .unwrap_or(DEFAULT_FORM_UPLOAD_MAX_BYTES)
            .min(HARD_MAX_FORM_UPLOAD_BYTES);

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
        let file_ext = ext
            .as_deref()
            .unwrap_or_else(|| default_extension_for_mime(sniffed_mime));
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

        let target_safe = self.resolve_stored_file(&rel_inside_uploads)?;

        let sha256_hex = hex::encode(Sha256::digest(bytes));
        let write_bytes = bytes.to_vec();
        let write_path = target_safe.clone();
        tokio::task::spawn_blocking(move || atomic_write_bytes(write_path.as_path(), &write_bytes))
            .await
            .map_err(|e| FormUploadError::Io(std::io::Error::other(e.to_string())))?
            .map_err(|e| FormUploadError::Io(std::io::Error::other(e.to_string())))?;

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

        let record = db::transaction(async move |_tx| {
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
        .await
        .map_err(|e| {
            // Roll back disk write on DB failure.
            let _ = fs::remove_file(target_safe.as_path());
            FormUploadError::Database(e.to_string())
        })?;

        Ok(StoredFormUpload {
            record,
            field_handle: field.handle.clone(),
        })
    }

    /// Reads raw bytes of a stored private/ephemeral upload within `max_bytes` using `SafePath`.
    pub async fn read_upload_bytes(
        &self,
        file: &FormSubmissionFile,
        max_bytes: u64,
    ) -> Result<Vec<u8>, FormUploadError> {
        let safe_path = self.resolve_stored_file(&file.stored_path)?;
        let name = file.original_name.clone();

        tokio::task::spawn_blocking(move || {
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

    /// Deletes a single upload file from private storage (ignoring `NotFound`) and stamps `deleted_at`.
    pub async fn delete_upload_file(
        &self,
        file: &FormSubmissionFile,
    ) -> Result<bool, FormUploadError> {
        let safe_path = self.resolve_stored_file(&file.stored_path)?;
        let removed_disk = tokio::task::spawn_blocking(move || match fs::remove_file(safe_path.as_path()) {
            Ok(()) => Ok(true),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(err),
        })
        .await
        .map_err(|e| FormUploadError::Io(std::io::Error::other(e.to_string())))??;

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

    /// Removes physical files for all uploads linked to `submission_db_id` prior to deleting the submission row.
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
    /// (or explicit `file_ids`) have settled out of `"pending"`.
    pub async fn cleanup_ephemeral_if_settled(
        &self,
        submission_db_id: Option<i64>,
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
        let expired = FormSubmissionFile::query()
            .filter(
                FormSubmissionFile::storage_mode.eq("ephemeral_email_only")
                    & FormSubmissionFile::deleted_at.is_null()
                    & FormSubmissionFile::ephemeral_expires_at.le(cutoff),
            )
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
}
