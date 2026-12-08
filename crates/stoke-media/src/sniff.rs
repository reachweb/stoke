//! Binary magic-byte MIME sniffing, executable rejection, and MIME allowlist matching.

use std::path::Path;

use crate::disk::MediaError;

/// Sniffs the real MIME type from magic bytes and verifies consistency with `file_name`.
///
/// Explicitly rejects executables, shell scripts, PHP scripts, and HTML documents regardless
/// of the supplied filename extension.
pub fn sniff_mime_type(bytes: &[u8], file_name: &str) -> Result<String, MediaError> {
    if bytes.is_empty() {
        return Err(MediaError::EmptyUpload);
    }

    // 1. Explicitly reject disguised executables, scripts, and HTML regardless of filename.
    if let Some(dangerous_mime) = detect_executable_or_script(bytes) {
        return Err(MediaError::DisallowedMimeType {
            mime: dangerous_mime.to_owned(),
        });
    }

    // 2. Sniff genuine binary or SVG signatures.
    let detected = detect_supported_magic(bytes).ok_or_else(|| MediaError::DisallowedMimeType {
        mime: "application/octet-stream".to_owned(),
    })?;

    // 3. Verify filename extension consistency when an extension is present.
    if let Some(ext) = Path::new(file_name)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        && !extension_matches_mime(&ext, detected)
    {
        let declared = guess_content_type(file_name)
            .map(str::to_owned)
            .unwrap_or_else(|| format!("extension:.{ext}"));
        return Err(MediaError::MimeMismatch {
            declared,
            detected: detected.to_owned(),
        });
    }

    Ok(detected.to_owned())
}

/// Normalizes common HTTP client MIME aliases (e.g., `"image/jpg"` -> `"image/jpeg"`).
pub(crate) fn normalize_declared_mime(raw: &str) -> String {
    let base = raw
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match base.as_str() {
        "image/jpg" | "image/pjpeg" => "image/jpeg".to_owned(),
        "image/x-png" => "image/png".to_owned(),
        _ => base,
    }
}

/// Checks whether `detected_mime` matches any entry in `allowlist` (supporting `"image/*"` wildcards).
#[must_use]
pub fn mime_matches_allowlist(detected_mime: &str, allowlist: &[String]) -> bool {
    let detected = normalize_declared_mime(detected_mime);
    let Some((det_type, _)) = detected.split_once('/') else {
        return false;
    };

    allowlist.iter().any(|entry| {
        let candidate = normalize_declared_mime(entry);
        if candidate == "*/*" || candidate == detected {
            return true;
        }
        if let Some(prefix) = candidate.strip_suffix("/*") {
            return prefix == det_type;
        }
        false
    })
}

pub(crate) fn is_raster_image_mime(mime: &str) -> bool {
    matches!(
        mime,
        "image/jpeg" | "image/png" | "image/gif" | "image/webp" | "image/avif"
    )
}

pub(crate) fn guess_content_type(path: &str) -> Option<&'static str> {
    let ext = Path::new(path)
        .extension()
        .and_then(|ext| ext.to_str())?
        .to_ascii_lowercase();

    match ext.as_str() {
        "avif" => Some("image/avif"),
        "css" => Some("text/css"),
        "gif" => Some("image/gif"),
        "html" | "htm" => Some("text/html"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "js" | "mjs" => Some("text/javascript"),
        "json" => Some("application/json"),
        "md" | "markdown" => Some("text/markdown"),
        "mp4" | "m4v" => Some("video/mp4"),
        "pdf" => Some("application/pdf"),
        "png" => Some("image/png"),
        "svg" => Some("image/svg+xml"),
        "txt" => Some("text/plain"),
        "webp" => Some("image/webp"),
        "xml" => Some("application/xml"),
        _ => None,
    }
}

fn detect_executable_or_script(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x7fELF") {
        return Some("application/x-elf");
    }
    if bytes.len() >= 4 {
        match &bytes[0..4] {
            [0xFE, 0xED, 0xFA, 0xCE]
            | [0xFE, 0xED, 0xFA, 0xCF]
            | [0xCE, 0xFA, 0xED, 0xFE]
            | [0xCF, 0xFA, 0xED, 0xFE]
            | [0xCA, 0xFE, 0xBA, 0xBE]
            | [0xBE, 0xBA, 0xFE, 0xCA] => return Some("application/x-mach-binary"),
            _ => {}
        }
    }
    if bytes.starts_with(b"MZ") {
        return Some("application/vnd.microsoft.portable-executable");
    }
    if bytes.starts_with(b"#!") {
        return Some("text/x-shellscript");
    }

    // Inspect leading text (stripping optional UTF-8 BOM and ASCII whitespace) for HTML/scripts.
    let trimmed = strip_bom_and_ascii_ws(bytes);
    let prefix_len = trimmed.len().min(64);
    let prefix_lower: Vec<u8> = trimmed[..prefix_len]
        .iter()
        .map(u8::to_ascii_lowercase)
        .collect();

    if prefix_lower.starts_with(b"<!doctype html")
        || starts_with_tag(&prefix_lower, b"<html")
        || starts_with_tag(&prefix_lower, b"<script")
    {
        return Some("text/html");
    }
    if prefix_lower.starts_with(b"<?php") {
        return Some("application/x-httpd-php");
    }

    None
}

fn detect_supported_magic(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 3 && bytes[0..3] == [0xFF, 0xD8, 0xFF] {
        return Some("image/jpeg");
    }
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Some("image/png");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if let Some(bmff_mime) = detect_iso_bmff(bytes) {
        return Some(bmff_mime);
    }
    if bytes.starts_with(b"%PDF-") {
        return Some("application/pdf");
    }
    if looks_like_svg(bytes) {
        return Some("image/svg+xml");
    }
    None
}

fn detect_iso_bmff(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() < 12 || &bytes[4..8] != b"ftyp" {
        return None;
    }

    let declared_size = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    let box_end = if declared_size >= 12 {
        declared_size.min(bytes.len()).min(128)
    } else {
        bytes.len().min(64)
    };

    let major = &bytes[8..12];
    let mut brands: Vec<&[u8]> = vec![major];
    let mut offset = 16;
    while offset + 4 <= box_end {
        brands.push(&bytes[offset..offset + 4]);
        offset += 4;
    }

    if brands.iter().any(|b| matches!(*b, b"avif" | b"avis")) {
        return Some("image/avif");
    }
    if brands.iter().any(|b| {
        matches!(
            *b,
            b"isom" | b"mp41" | b"mp42" | b"M4V " | b"qt  " | b"iso2" | b"avc1"
        )
    }) {
        return Some("video/mp4");
    }

    None
}

fn looks_like_svg(bytes: &[u8]) -> bool {
    if bytes.contains(&0) {
        return false;
    }
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    let mut rest = text.strip_prefix('\u{FEFF}').unwrap_or(text).trim_start();

    loop {
        if let Some(after_pi) = rest.strip_prefix("<?") {
            let Some(end) = after_pi.find("?>") else {
                return false;
            };
            rest = after_pi[end + 2..].trim_start();
            continue;
        }
        if let Some(after_comment) = rest.strip_prefix("<!--") {
            let Some(end) = after_comment.find("-->") else {
                return false;
            };
            rest = after_comment[end + 3..].trim_start();
            continue;
        }
        let lower_prefix: String = rest
            .chars()
            .take(10)
            .collect::<String>()
            .to_ascii_lowercase();
        if lower_prefix.starts_with("<!doctype") {
            if let Some(next_rest) = skip_doctype_declaration(rest) {
                rest = next_rest.trim_start();
                continue;
            }
            return false;
        }
        break;
    }

    let lower_head: Vec<u8> = rest
        .as_bytes()
        .iter()
        .take(16)
        .map(u8::to_ascii_lowercase)
        .collect();
    starts_with_tag(&lower_head, b"<svg")
}

fn skip_doctype_declaration(input: &str) -> Option<&str> {
    let bytes = input.as_bytes();
    let mut in_subset = false;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'[' => in_subset = true,
            b']' => in_subset = false,
            b'>' if !in_subset => return Some(&input[i + 1..]),
            _ => {}
        }
        i += 1;
    }
    None
}

fn strip_bom_and_ascii_ws(mut bytes: &[u8]) -> &[u8] {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        bytes = &bytes[3..];
    }
    while let Some(&first) = bytes.first() {
        if first.is_ascii_whitespace() {
            bytes = &bytes[1..];
        } else {
            break;
        }
    }
    bytes
}

fn starts_with_tag(lower: &[u8], tag: &[u8]) -> bool {
    if !lower.starts_with(tag) {
        return false;
    }
    match lower.get(tag.len()) {
        None => true,
        Some(&b) => b.is_ascii_whitespace() || b == b'>' || b == b'/',
    }
}

fn extension_matches_mime(ext: &str, mime: &str) -> bool {
    match mime {
        "image/jpeg" => matches!(ext, "jpg" | "jpeg"),
        "image/png" => ext == "png",
        "image/gif" => ext == "gif",
        "image/webp" => ext == "webp",
        "image/avif" => ext == "avif",
        "application/pdf" => ext == "pdf",
        "video/mp4" => matches!(ext, "mp4" | "m4v"),
        "image/svg+xml" => ext == "svg",
        _ => false,
    }
}
