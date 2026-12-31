//! Canonical media extension-to-MIME inference shared across Stoke crates.
//!
//! Used as a consistent fallback whenever an asset lacks a `.meta/<file>.yaml` sidecar
//! (e.g., manually copied audio/video/image assets validated against `allowed_mime_types`
//! or served directly via `/assets/*`).

use std::path::Path;

/// Infers a canonical MIME type from a file extension (case-insensitive, with or without leading `.`).
#[must_use]
pub fn infer_mime_from_ext(ext: &str) -> Option<&'static str> {
    let clean = ext.trim().trim_start_matches('.').to_ascii_lowercase();
    match clean.as_str() {
        // Images
        "jpg" | "jpeg" => Some("image/jpeg"),
        "png" => Some("image/png"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "avif" => Some("image/avif"),
        "svg" => Some("image/svg+xml"),
        "ico" => Some("image/x-icon"),
        "bmp" => Some("image/bmp"),
        "tif" | "tiff" => Some("image/tiff"),
        "heic" => Some("image/heic"),
        "heif" => Some("image/heif"),
        // Audio
        "mp3" => Some("audio/mpeg"),
        "m4a" | "m4b" => Some("audio/mp4"),
        "aac" => Some("audio/aac"),
        "wav" => Some("audio/wav"),
        "ogg" | "oga" | "opus" => Some("audio/ogg"),
        "flac" => Some("audio/flac"),
        "weba" => Some("audio/webm"),
        // Video
        "mp4" | "m4v" => Some("video/mp4"),
        "webm" => Some("video/webm"),
        "mov" => Some("video/quicktime"),
        "ogv" => Some("video/ogg"),
        // Documents, web assets, fonts & archives
        "pdf" => Some("application/pdf"),
        "json" => Some("application/json"),
        "txt" => Some("text/plain"),
        "md" | "markdown" => Some("text/markdown"),
        "html" | "htm" => Some("text/html"),
        "css" => Some("text/css"),
        "js" | "mjs" => Some("text/javascript"),
        "xml" => Some("application/xml"),
        "zip" => Some("application/zip"),
        "csv" => Some("text/csv"),
        "vtt" => Some("text/vtt"),
        "woff" => Some("font/woff"),
        "woff2" => Some("font/woff2"),
        "ttf" => Some("font/ttf"),
        "otf" => Some("font/otf"),
        _ => None,
    }
}

/// Infers a canonical MIME type from a filesystem path's extension.
#[must_use]
pub fn infer_mime_from_extension(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?;
    infer_mime_from_ext(ext)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn infers_common_audio_and_video_extensions() {
        assert_eq!(infer_mime_from_extension(Path::new("audio/clip.m4a")), Some("audio/mp4"));
        assert_eq!(infer_mime_from_extension(Path::new("audio/book.M4B")), Some("audio/mp4"));
        assert_eq!(infer_mime_from_extension(Path::new("audio/song.mp3")), Some("audio/mpeg"));
        assert_eq!(infer_mime_from_extension(Path::new("audio/tone.wav")), Some("audio/wav"));
        assert_eq!(infer_mime_from_extension(Path::new("audio/voice.ogg")), Some("audio/ogg"));
        assert_eq!(infer_mime_from_extension(Path::new("audio/voice.oga")), Some("audio/ogg"));
        assert_eq!(infer_mime_from_extension(Path::new("audio/voice.opus")), Some("audio/ogg"));
        assert_eq!(infer_mime_from_extension(Path::new("audio/master.flac")), Some("audio/flac"));
        assert_eq!(infer_mime_from_extension(Path::new("audio/web.weba")), Some("audio/webm"));
        assert_eq!(infer_mime_from_extension(Path::new("audio/raw.aac")), Some("audio/aac"));
        assert_eq!(infer_mime_from_extension(Path::new("video/hero.mp4")), Some("video/mp4"));
        assert_eq!(infer_mime_from_extension(Path::new("video/hero.m4v")), Some("video/mp4"));
        assert_eq!(infer_mime_from_extension(Path::new("video/clip.mov")), Some("video/quicktime"));
        assert_eq!(infer_mime_from_extension(Path::new("video/clip.webm")), Some("video/webm"));
        assert_eq!(infer_mime_from_extension(Path::new("unknown.bin")), None);
    }
}
