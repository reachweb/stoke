//! Bounded, magic-byte-verified multimodal asset attachment loader (`safe_asset_attachment`).

use std::path::Path;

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

/// Magic-byte sniffer delegating to `stoke_media::sniff_mime_type` first (blocking executables,
/// shell/PHP scripts, HTML, and detecting images/PDF/SVG), with a strict secondary check for
/// genuine audio container signatures (WAV, MP3, OGG, FLAC, M4A, WebM) needed by `ai::transcribe`.
fn sniff_attachment_mime(bytes: &[u8], file_name: &str) -> Result<String, AiAttachmentError> {
    match sniff_mime_type(bytes, file_name) {
        Ok(mime) => {
            // Audio-only `.mp4` files with Apple `M4A ` / `M4B ` major brand sniff as `video/mp4`
            // in `stoke_media`; normalize them to `audio/mp4` so `audio/*` allowlists accept them.
            if mime == "video/mp4" && is_m4a_audio_container(bytes) {
                verify_audio_extension_matches(file_name, "audio/mp4")?;
                Ok("audio/mp4".to_owned())
            } else {
                Ok(mime)
            }
        }
        Err(MediaError::EmptyUpload) => Err(AiAttachmentError::EmptyFile),
        Err(MediaError::MimeMismatch { declared, detected }) => {
            if detected == "image/svg+xml" {
                Err(AiAttachmentError::SvgNotAllowed)
            } else if detected == "video/mp4" && is_m4a_audio_container(bytes) {
                verify_audio_extension_matches(file_name, "audio/mp4")?;
                Ok("audio/mp4".to_owned())
            } else {
                Err(AiAttachmentError::MimeMismatch { declared, detected })
            }
        }
        Err(MediaError::DisallowedMimeType { mime }) if mime == "application/octet-stream" => {
            // Only fall back to strict audio magic detection when `sniff_mime_type` did NOT
            // identify an executable/HTML/PHP script/SVG.
            if let Some(audio_mime) = detect_audio_magic(bytes) {
                verify_audio_extension_matches(file_name, audio_mime)?;
                Ok(audio_mime.to_owned())
            } else {
                Err(AiAttachmentError::DisallowedMime { mime })
            }
        }
        Err(MediaError::DisallowedMimeType { mime }) => {
            Err(AiAttachmentError::DisallowedMime { mime })
        }
        Err(other) => Err(AiAttachmentError::Storage(other.to_string())),
    }
}

fn is_m4a_audio_container(bytes: &[u8]) -> bool {
    bytes.len() >= 12
        && &bytes[4..8] == b"ftyp"
        && matches!(&bytes[8..12], b"M4A " | b"M4B ")
}

fn is_valid_id3v2_header(bytes: &[u8]) -> bool {
    bytes.len() >= 10
        && bytes.starts_with(b"ID3")
        && bytes[3] < 0xFF
        && bytes[4] < 0xFF
        && bytes[6..10].iter().all(|&b| b < 0x80)
}

/// Validates a strict 4-byte MPEG Layer III (MP3) frame header, rejecting UTF-16LE BOMs
/// (`0xFF 0xFE`) and arbitrary `0xFF 0xFF` binary prefixes.
fn is_valid_mp3_frame_sync(bytes: &[u8]) -> bool {
    if bytes.len() < 4 || bytes[0] != 0xFF {
        return false;
    }
    let b1 = bytes[1];
    let b2 = bytes[2];
    let sync_ok = (b1 & 0xE0) == 0xE0;
    let version_ok = (b1 & 0x18) != 0x08;
    let layer_iii = (b1 & 0x06) == 0x02;
    let bitrate_ok = (b2 & 0xF0) != 0xF0 && (b2 & 0xF0) != 0x00;
    let sample_rate_ok = (b2 & 0x0C) != 0x0C;
    sync_ok && version_ok && layer_iii && bitrate_ok && sample_rate_ok
}

fn detect_audio_magic(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WAVE" {
        return Some("audio/wav");
    }
    if bytes.starts_with(b"OggS") {
        return Some("audio/ogg");
    }
    if bytes.starts_with(b"fLaC") {
        return Some("audio/flac");
    }
    if is_valid_id3v2_header(bytes) || is_valid_mp3_frame_sync(bytes) {
        return Some("audio/mpeg");
    }
    if is_m4a_audio_container(bytes) {
        return Some("audio/mp4");
    }
    if bytes.len() >= 4 && bytes[0..4] == [0x1A, 0x45, 0xDF, 0xA3] {
        return Some("audio/webm");
    }
    None
}

fn verify_audio_extension_matches(
    file_name: &str,
    detected_mime: &str,
) -> Result<(), AiAttachmentError> {
    let Some(ext) = Path::new(file_name)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
    else {
        return Ok(());
    };
    let matches = match detected_mime {
        "audio/wav" => ext == "wav",
        "audio/ogg" => matches!(ext.as_str(), "ogg" | "oga" | "opus"),
        "audio/flac" => ext == "flac",
        "audio/mpeg" => ext == "mp3",
        "audio/mp4" => matches!(ext.as_str(), "m4a" | "mp4"),
        "audio/webm" => matches!(ext.as_str(), "webm" | "weba"),
        _ => false,
    };
    if !matches {
        return Err(AiAttachmentError::MimeMismatch {
            declared: format!("extension:.{ext}"),
            detected: detected_mime.to_owned(),
        });
    }
    Ok(())
}
