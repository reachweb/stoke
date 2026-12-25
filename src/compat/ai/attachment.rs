//! Bounded, magic-byte-verified multimodal asset attachment loader (`safe_asset_attachment`).

use laravel::ai::Attachment;
use laravel::http::StatusCode;
use stoke_core::fs::{SafePath, SafePathError};
use stoke_media::{
    MediaError, MediaService, is_sidecar_path, mime_matches_allowlist, normalize_asset_rel_path,
    sniff_mime_type,
};
use thiserror::Error;

/// Errors returned by [`safe_asset_attachment`].
#[derive(Debug, Error)]
pub enum AiAttachmentError {
    /// Relative asset path failed normalization, contained traversal/sidecar segments, or escaped root.
    #[error("invalid asset path: {0}")]
    InvalidPath(String),

    /// Requested asset does not exist on the media disk.
    #[error("asset not found: '{path}'")]
    NotFound {
        /// Normalized relative asset path.
        path: String,
    },

    /// Asset payload was empty (`0` bytes).
    #[error("asset file is empty")]
    EmptyFile,

    /// Asset exceeded the caller-configured `max_bytes` ceiling.
    #[error("asset size ({size} bytes) exceeds AI attachment limit ({max_bytes} bytes)")]
    TooLarge {
        /// Observed size in bytes.
        size: u64,
        /// Configured byte ceiling.
        max_bytes: u64,
    },

    /// SVG attachments are unconditionally blocked for AI multimodal calls.
    #[error("SVG assets are not permitted as AI attachments")]
    SvgNotAllowed,

    /// Sniffed MIME type is not allowed by `allowed_mimes` or is a dangerous binary/script format.
    #[error("disallowed AI attachment MIME type '{mime}'")]
    DisallowedMime {
        /// Detected MIME type.
        mime: String,
    },

    /// Filename extension conflicted with sniffed magic bytes.
    #[error("AI attachment MIME mismatch: declared '{declared}' does not match detected '{detected}'")]
    MimeMismatch {
        /// Extension-inferred MIME type.
        declared: String,
        /// Magic-byte sniffed MIME type.
        detected: String,
    },

    /// Underlying media disk read failed.
    #[error("failed to read asset for AI attachment: {0}")]
    Storage(String),
}

impl AiAttachmentError {
    /// HTTP status code suitable for Control Panel JSON error responses.
    #[must_use]
    pub const fn status_code(&self) -> StatusCode {
        match self {
            Self::InvalidPath(_) => StatusCode::BAD_REQUEST,
            Self::NotFound { .. } => StatusCode::NOT_FOUND,
            Self::TooLarge { .. } => StatusCode::PAYLOAD_TOO_LARGE,
            Self::EmptyFile
            | Self::SvgNotAllowed
            | Self::DisallowedMime { .. }
            | Self::MimeMismatch { .. } => StatusCode::UNPROCESSABLE_ENTITY,
            Self::Storage(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    /// Canonical snake_case JSON error code.
    #[must_use]
    pub const fn error_code(&self) -> &'static str {
        match self {
            Self::InvalidPath(_) => "invalid_asset_path",
            Self::NotFound { .. } => "asset_not_found",
            Self::TooLarge { .. } => "attachment_too_large",
            Self::EmptyFile => "empty_attachment",
            Self::SvgNotAllowed => "svg_attachment_blocked",
            Self::DisallowedMime { .. } => "disallowed_attachment_mime",
            Self::MimeMismatch { .. } => "attachment_mime_mismatch",
            Self::Storage(_) => "attachment_storage_error",
        }
    }
}

/// Safely reads an asset through [`MediaService`] and [`SafePath`] with a strict byte ceiling,
/// magic-byte MIME verification, and unconditional SVG rejection, returning a base64-backed
/// [`laravel::ai::Attachment::from_bytes`].
///
/// Works transparently across both local filesystem disks and remote S3 disks (`StokeDisk`).
/// Offloads filesystem canonicalization, magic-byte inspection, and base64 encoding onto
/// `tokio::task::spawn_blocking` so Tokio async worker threads are never blocked.
/// Never delegates to `Attachment::from_path` or `Attachment::from_storage`.
pub async fn safe_asset_attachment(
    media: &MediaService,
    rel_path: &str,
    max_bytes: u64,
    allowed_mimes: &[&str],
) -> Result<Attachment, AiAttachmentError> {
    if max_bytes == 0 {
        return Err(AiAttachmentError::TooLarge {
            size: 0,
            max_bytes: 0,
        });
    }

    let normalized = normalize_asset_rel_path(rel_path)
        .map_err(|err| AiAttachmentError::InvalidPath(err.to_string()))?;

    if is_sidecar_path(&normalized) {
        return Err(AiAttachmentError::InvalidPath(
            "metadata sidecar files cannot be attached to AI requests".to_owned(),
        ));
    }

    // Defense in depth: verify `SafePath` explicitly on a blocking thread when backed by a local
    // filesystem root so symlinks escaping the asset root are rejected without stalling async workers.
    if let Some(root) = media.disk().local_path("") {
        let normalized_for_check = normalized.clone();
        tokio::task::spawn_blocking(move || match SafePath::resolve(&root, &normalized_for_check) {
            Ok(_) => Ok(()),
            Err(SafePathError::InvalidRoot { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                Err(AiAttachmentError::NotFound {
                    path: normalized_for_check,
                })
            }
            Err(err) => Err(AiAttachmentError::InvalidPath(err.to_string())),
        })
        .await
        .map_err(|err| AiAttachmentError::Storage(format!("attachment path check failed: {err}")))??;
    }

    let bytes = media
        .disk()
        .get_bytes(&normalized, max_bytes)
        .await
        .map_err(map_media_read_error)?
        .ok_or_else(|| AiAttachmentError::NotFound {
            path: normalized.clone(),
        })?;

    if bytes.is_empty() {
        return Err(AiAttachmentError::EmptyFile);
    }

    let observed_len = bytes.len() as u64;
    if observed_len > max_bytes {
        return Err(AiAttachmentError::TooLarge {
            size: observed_len,
            max_bytes,
        });
    }

    let file_name = normalized
        .rsplit('/')
        .next()
        .unwrap_or(normalized.as_str())
        .to_owned();
    let allowlist: Vec<String> = allowed_mimes
        .iter()
        .map(|entry| (*entry).to_owned())
        .collect();

    // Offload magic-byte sniffing and base64 encoding (up to `max_attachment_bytes`) off the
    // Tokio async worker pool.
    tokio::task::spawn_blocking(move || {
        let detected_mime = sniff_attachment_mime(&bytes, &file_name)?;

        // Unconditionally block SVGs regardless of caller allowlist (even `image/*` or `*/*`).
        if detected_mime == "image/svg+xml" {
            return Err(AiAttachmentError::SvgNotAllowed);
        }

        if allowlist.is_empty() || !mime_matches_allowlist(&detected_mime, &allowlist) {
            return Err(AiAttachmentError::DisallowedMime {
                mime: detected_mime,
            });
        }

        Ok(Attachment::from_bytes(bytes, detected_mime).name(file_name))
    })
    .await
    .map_err(|err| AiAttachmentError::Storage(format!("attachment encoding task failed: {err}")))?
}

fn map_media_read_error(err: MediaError) -> AiAttachmentError {
    match err {
        MediaError::InvalidPath(msg) => AiAttachmentError::InvalidPath(msg),
        MediaError::FileTooLarge { size, max_bytes } => {
            AiAttachmentError::TooLarge { size, max_bytes }
        }
        MediaError::AssetNotFound(path) => AiAttachmentError::NotFound { path },
        other => AiAttachmentError::Storage(other.to_string()),
    }
}

/// Magic-byte sniffer delegating directly to `stoke_media::sniff_mime_type` (which enforces
/// executable/script/HTML blocking, strict image/PDF/SVG/audio magic bytes, and extension match).
fn sniff_attachment_mime(bytes: &[u8], file_name: &str) -> Result<String, AiAttachmentError> {
    match sniff_mime_type(bytes, file_name) {
        Ok(mime) => Ok(mime),
        Err(MediaError::EmptyUpload) => Err(AiAttachmentError::EmptyFile),
        Err(MediaError::MimeMismatch { declared, detected }) => {
            if detected == "image/svg+xml" {
                Err(AiAttachmentError::SvgNotAllowed)
            } else {
                Err(AiAttachmentError::MimeMismatch { declared, detected })
            }
        }
        Err(MediaError::DisallowedMimeType { mime }) => {
            Err(AiAttachmentError::DisallowedMime { mime })
        }
        Err(other) => Err(AiAttachmentError::Storage(other.to_string())),
    }
}
