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
    let detected = detect_supported_magic(bytes, file_name).ok_or_else(|| {
        MediaError::DisallowedMimeType {
            mime: "application/octet-stream".to_owned(),
        }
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
        "audio/mp3" => "audio/mpeg".to_owned(),
        "audio/wave" | "audio/x-wav" => "audio/wav".to_owned(),
        "audio/x-m4a" | "audio/m4a" => "audio/mp4".to_owned(),
        "audio/x-flac" => "audio/flac".to_owned(),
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
    stoke_core::media::infer_mime_from_extension(Path::new(path))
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

fn detect_supported_magic(bytes: &[u8], file_name: &str) -> Option<&'static str> {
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
    if let Some(webm_mime) = detect_ebml_webm(bytes, file_name) {
        return Some(webm_mime);
    }
    if let Some(bmff_mime) = detect_iso_bmff(bytes, file_name) {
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

#[derive(Debug, Default, Clone, Copy)]
struct WebmTrackKinds {
    has_video: bool,
    has_audio: bool,
    has_other_non_audio: bool,
    complete: bool,
}

/// Parses an EBML Header (`0x1A 0x45 0xDF 0xA3`), verifies its `DocType` element (`0x42 0x82`)
/// is strictly `"webm"`, and inspects `Segment` (`0x18538067`) -> `Tracks` (`0x1654AE6B`) ->
/// `TrackEntry` (`0xAE`) `TrackType` (`0x83`) / `CodecID` (`0x86`) elements so audio-only
/// `.webm` recordings (`A_OPUS`, `A_VORBIS`, no video or other non-audio tracks) sniff as
/// `"audio/webm"`. Fails closed to `"video/webm"` whenever payload bytes follow the EBML header
/// and `Tracks` is not completely proven audio-only.
fn detect_ebml_webm(bytes: &[u8], file_name: &str) -> Option<&'static str> {
    if bytes.len() < 8 || bytes[0..4] != [0x1A, 0x45, 0xDF, 0xA3] {
        return None;
    }

    let (header_size, size_len) = decode_ebml_vint_size(&bytes[4..])?;
    let body_start = 4 + size_len;
    let header_len = usize::try_from(header_size).ok()?;
    let ebml_end = body_start.checked_add(header_len)?;
    let header_end = ebml_end.min(bytes.len()).min(512);

    let mut cursor = body_start;
    let mut is_webm = false;
    while cursor < header_end {
        let (elem_id, id_len) = decode_ebml_element_id(&bytes[cursor..header_end])?;
        cursor += id_len;
        let (elem_size, elem_size_len) = decode_ebml_vint_size(&bytes[cursor..header_end])?;
        cursor += elem_size_len;
        let elem_len = usize::try_from(elem_size).ok()?;
        let elem_end = cursor.checked_add(elem_len)?;
        if elem_end > header_end {
            break;
        }
        if elem_id == 0x4282 {
            // EBML DocType strings may be null-padded; trim trailing NUL bytes before comparing.
            let raw = &bytes[cursor..elem_end];
            let trimmed = match raw.iter().position(|&b| b == 0) {
                Some(idx) => &raw[..idx],
                None => raw,
            };
            is_webm = trimmed == b"webm";
            break;
        }
        cursor = elem_end;
    }

    if !is_webm {
        return None;
    }

    if ebml_end < bytes.len() {
        let tracks = inspect_webm_tracks(bytes, ebml_end);
        return if tracks.complete
            && tracks.has_audio
            && !tracks.has_video
            && !tracks.has_other_non_audio
        {
            Some("audio/webm")
        } else {
            Some("video/webm")
        };
    }

    let is_weba = Path::new(file_name)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("weba"));
    if ebml_end == bytes.len() && is_weba {
        Some("audio/webm")
    } else {
        Some("video/webm")
    }
}

/// Inspects WebM `Segment` (`0x18538067`) -> `Tracks` (`0x1654AE6B`) -> `TrackEntry` (`0xAE`)
/// elements within a bounded prefix (`64 KiB`) and strict step caps, supporting unknown-size
/// VINT segments produced by browser `MediaRecorder` audio captures.
///
/// Marks `complete = true` strictly when at least one `Tracks` element was parsed cleanly
/// (allowing only `TrackEntry` `0xAE`, `Void` `0xEC`, and `CRC-32` `0xBF` inside `Tracks`, or
/// terminating an unknown-size `Tracks` on sibling `Cluster` `0x1F43B675`) AND all Segment
/// children through `Cluster` or end-of-segment (including any duplicate `Tracks` elements) were
/// scanned without hitting `MAX_SCAN_BYTES`, `MAX_SEGMENT_CHILDREN`, `MAX_TRACK_ENTRIES`,
/// `MAX_TRACK_FIELDS`, unknown-size child elements, or truncated/malformed bytes.
fn inspect_webm_tracks(bytes: &[u8], after_ebml_header: usize) -> WebmTrackKinds {
    const MAX_SCAN_BYTES: usize = 64 * 1024;
    const MAX_TOP_ELEMENTS: usize = 16;
    const MAX_SEGMENT_CHILDREN: usize = 64;
    const MAX_TRACK_ENTRIES: usize = 64;
    const MAX_TRACK_FIELDS: usize = 128;

    let scan_end = bytes.len().min(MAX_SCAN_BYTES);
    let mut cursor = after_ebml_header;
    let mut kinds = WebmTrackKinds::default();

    let mut seg_limit = None;
    let mut top_steps = 0usize;
    while cursor < scan_end && top_steps < MAX_TOP_ELEMENTS {
        top_steps += 1;
        let Some((elem_id, id_len)) = decode_ebml_element_id(&bytes[cursor..scan_end]) else {
            break;
        };
        cursor += id_len;
        let Some((elem_size, size_len)) =
            decode_ebml_vint_size_allow_unknown(&bytes[cursor..scan_end])
        else {
            break;
        };
        cursor += size_len;

        if elem_id == 0x1853_8067 {
            let (end, truncated) = match elem_size {
                Some(sz) => {
                    let declared =
                        cursor.saturating_add(usize::try_from(sz).unwrap_or(usize::MAX));
                    if declared > scan_end {
                        (scan_end, true)
                    } else {
                        (declared, false)
                    }
                }
                None => (scan_end, scan_end < bytes.len()),
            };
            seg_limit = Some((end, truncated));
            break;
        }

        let Some(len) = elem_size.and_then(|sz| usize::try_from(sz).ok()) else {
            break;
        };
        let Some(next) = cursor.checked_add(len) else {
            break;
        };
        if next > scan_end {
            break;
        }
        cursor = next;
    }

    let Some((segment_end, segment_truncated)) = seg_limit else {
        return kinds;
    };

    let mut saw_tracks = false;
    let mut tracks_all_clean = true;
    let mut terminated_by_cluster = false;
    let mut segment_scan_clean = true;
    let mut seg_steps = 0usize;

    while cursor < segment_end {
        if seg_steps >= MAX_SEGMENT_CHILDREN {
            segment_scan_clean = false;
            break;
        }
        seg_steps += 1;

        let Some((elem_id, id_len)) = decode_ebml_element_id(&bytes[cursor..segment_end]) else {
            segment_scan_clean = false;
            break;
        };
        cursor += id_len;
        let Some((elem_size, size_len)) =
            decode_ebml_vint_size_allow_unknown(&bytes[cursor..segment_end])
        else {
            segment_scan_clean = false;
            break;
        };
        cursor += size_len;

        // `Cluster` (`0x1F43B675`) begins media frames; stop scanning once reached.
        if elem_id == 0x1F43_B675 {
            terminated_by_cluster = true;
            break;
        }

        if elem_id == 0x1654_AE6B {
            saw_tracks = true;
            let (tracks_end, tracks_definite) = match elem_size {
                Some(sz) => {
                    let Some(len) = usize::try_from(sz).ok() else {
                        tracks_all_clean = false;
                        break;
                    };
                    let Some(declared_end) = cursor.checked_add(len) else {
                        tracks_all_clean = false;
                        break;
                    };
                    // Fail closed if `Tracks` extends past `segment_end` / `MAX_SCAN_BYTES` / EOF.
                    if declared_end > segment_end {
                        tracks_all_clean = false;
                        break;
                    }
                    (declared_end, true)
                }
                None => (segment_end, false),
            };

            let mut t_cursor = cursor;
            let mut track_count = 0usize;
            let mut tracks_clean = true;
            let mut tracks_terminated_by_cluster = false;

            while t_cursor < tracks_end {
                if track_count >= MAX_TRACK_ENTRIES {
                    tracks_clean = false;
                    break;
                }
                track_count += 1;

                let Some((t_id, t_id_len)) = decode_ebml_element_id(&bytes[t_cursor..tracks_end])
                else {
                    tracks_clean = false;
                    break;
                };
                // An unknown-size `Tracks` element ends cleanly upon encountering a sibling `Cluster`.
                if !tracks_definite && t_id == 0x1F43_B675 {
                    tracks_terminated_by_cluster = true;
                    break;
                }
                // Only `TrackEntry` (`0xAE`), `Void` (`0xEC`), and `CRC-32` (`0xBF`) are permitted
                // inside `Tracks`; fail closed on any other element ID (e.g. a sibling `Tracks`
                // element immediately following an unknown-size `Tracks`).
                if !matches!(t_id, 0xAE | 0xEC | 0xBF) {
                    tracks_clean = false;
                    break;
                }
                t_cursor += t_id_len;

                let Some((t_size, t_size_len)) =
                    decode_ebml_vint_size_allow_unknown(&bytes[t_cursor..tracks_end])
                else {
                    tracks_clean = false;
                    break;
                };
                t_cursor += t_size_len;

                // Reject unknown-size `TrackEntry` / child elements inside `Tracks` (fail closed).
                let Some(t_len) = t_size.and_then(|sz| usize::try_from(sz).ok()) else {
                    tracks_clean = false;
                    break;
                };
                let Some(entry_end) = t_cursor.checked_add(t_len) else {
                    tracks_clean = false;
                    break;
                };
                if entry_end > tracks_end {
                    tracks_clean = false;
                    break;
                }

                if t_id == 0xAE {
                    let mut f_cursor = t_cursor;
                    let mut field_count = 0usize;
                    let mut entry_saw_audio = false;
                    let mut entry_saw_non_audio = false;

                    while f_cursor < entry_end {
                        if field_count >= MAX_TRACK_FIELDS {
                            tracks_clean = false;
                            break;
                        }
                        field_count += 1;

                        let Some((f_id, f_id_len)) =
                            decode_ebml_element_id(&bytes[f_cursor..entry_end])
                        else {
                            tracks_clean = false;
                            break;
                        };
                        f_cursor += f_id_len;
                        let Some((f_size, f_size_len)) =
                            decode_ebml_vint_size(&bytes[f_cursor..entry_end])
                        else {
                            tracks_clean = false;
                            break;
                        };
                        f_cursor += f_size_len;
                        let Some(f_len) = usize::try_from(f_size).ok() else {
                            tracks_clean = false;
                            break;
                        };
                        let Some(field_end) = f_cursor.checked_add(f_len) else {
                            tracks_clean = false;
                            break;
                        };
                        if field_end > entry_end {
                            tracks_clean = false;
                            break;
                        }

                        match f_id {
                            // `TrackType` (`0x83`): 1 = video, 2 = audio; any other value
                            // (notably 3 = Matroska `Complex` muxed video+audio) is non-audio.
                            0x83 => {
                                let Some(track_type) =
                                    decode_ebml_uint(&bytes[f_cursor..field_end])
                                else {
                                    tracks_clean = false;
                                    break;
                                };
                                match track_type {
                                    1 => {
                                        kinds.has_video = true;
                                        entry_saw_non_audio = true;
                                    }
                                    2 => {
                                        kinds.has_audio = true;
                                        entry_saw_audio = true;
                                    }
                                    _ => {
                                        kinds.has_other_non_audio = true;
                                        entry_saw_non_audio = true;
                                    }
                                }
                            }
                            // `CodecID` (`0x86`): `A_OPUS`/`A_VORBIS` vs `V_VP8`/`V_VP9`/`V_AV1`/other.
                            0x86 => {
                                let raw = &bytes[f_cursor..field_end];
                                let trimmed = match raw.iter().position(|&b| b == 0) {
                                    Some(idx) => &raw[..idx],
                                    None => raw,
                                };
                                if trimmed.starts_with(b"V_") {
                                    kinds.has_video = true;
                                    entry_saw_non_audio = true;
                                } else if trimmed.starts_with(b"A_") {
                                    kinds.has_audio = true;
                                    entry_saw_audio = true;
                                } else {
                                    kinds.has_other_non_audio = true;
                                    entry_saw_non_audio = true;
                                }
                            }
                            // `Video` settings master element (`0xE0`).
                            0xE0 => {
                                kinds.has_video = true;
                                entry_saw_non_audio = true;
                            }
                            _ => {}
                        }
                        f_cursor = field_end;
                    }

                    if !tracks_clean || f_cursor != entry_end {
                        tracks_clean = false;
                        break;
                    }
                    if !entry_saw_audio && !entry_saw_non_audio {
                        kinds.has_other_non_audio = true;
                    }
                }
                t_cursor = entry_end;
            }

            if tracks_definite {
                if !tracks_clean || t_cursor != tracks_end {
                    tracks_all_clean = false;
                    break;
                }
                // Continue scanning remaining Segment children until `Cluster` or `segment_end`
                // so a subsequent duplicate `Tracks` cannot smuggle video/non-audio tracks.
                cursor = tracks_end;
                continue;
            }

            if !tracks_clean || !tracks_terminated_by_cluster {
                tracks_all_clean = false;
                break;
            }
            terminated_by_cluster = true;
            break;
        }

        let Some(len) = elem_size.and_then(|sz| usize::try_from(sz).ok()) else {
            segment_scan_clean = false;
            break;
        };
        let Some(next) = cursor.checked_add(len) else {
            segment_scan_clean = false;
            break;
        };
        if next > segment_end {
            segment_scan_clean = false;
            break;
        }
        cursor = next;
    }

    let finished_segment =
        terminated_by_cluster || (segment_scan_clean && cursor == segment_end && !segment_truncated);
    kinds.complete = saw_tracks && tracks_all_clean && segment_scan_clean && finished_segment;
    kinds
}

fn decode_ebml_element_id(slice: &[u8]) -> Option<(u32, usize)> {
    let first = *slice.first()?;
    if first == 0 {
        return None;
    }
    let width = (first.leading_zeros() as usize) + 1;
    if width > 4 || slice.len() < width {
        return None;
    }
    let mut val = 0u32;
    for &b in &slice[..width] {
        val = (val << 8) | u32::from(b);
    }
    Some((val, width))
}

fn decode_ebml_vint_size(slice: &[u8]) -> Option<(u64, usize)> {
    let (size, width) = decode_ebml_vint_size_allow_unknown(slice)?;
    Some((size?, width))
}

fn decode_ebml_vint_size_allow_unknown(slice: &[u8]) -> Option<(Option<u64>, usize)> {
    let first = *slice.first()?;
    if first == 0 {
        return None;
    }
    let width = (first.leading_zeros() as usize) + 1;
    if width > 8 || slice.len() < width {
        return None;
    }
    let mask = if width == 8 { 0 } else { (1u8 << (8 - width)) - 1 };
    let mut val = u64::from(first & mask);
    for &b in &slice[1..width] {
        val = (val << 8) | u64::from(b);
    }
    let unknown_marker = (1u64 << (7 * width)) - 1;
    if val == unknown_marker {
        Some((None, width))
    } else {
        Some((Some(val), width))
    }
}

fn decode_ebml_uint(slice: &[u8]) -> Option<u64> {
    if slice.len() > 8 {
        return None;
    }
    let mut val = 0u64;
    for &b in slice {
        val = (val << 8) | u64::from(b);
    }
    Some(val)
}

#[derive(Debug, Default)]
struct IsoBmffTrackSummary {
    saw_moov: bool,
    has_audio: bool,
    has_video: bool,
    corrupt_moov: bool,
}

fn read_iso_box_header(slice: &[u8]) -> Option<(&[u8; 4], usize, usize)> {
    if slice.len() < 8 {
        return None;
    }
    let raw_size = u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]);
    let box_type: &[u8; 4] = slice[4..8].try_into().ok()?;
    let (header_len, total_size) = match raw_size {
        0 => (8usize, slice.len()),
        1 => {
            if slice.len() < 16 {
                return None;
            }
            let ext_size = u64::from_be_bytes([
                slice[8], slice[9], slice[10], slice[11], slice[12], slice[13], slice[14],
                slice[15],
            ]);
            let total = usize::try_from(ext_size).ok()?;
            if total < 16 {
                return None;
            }
            (16usize, total)
        }
        n if n >= 8 => (8usize, n as usize),
        _ => return None,
    };
    Some((box_type, header_len, total_size))
}

fn inspect_iso_bmff_moov(
    moov_payload: &[u8],
    summary: &mut IsoBmffTrackSummary,
    boxes_visited: &mut usize,
) {
    const MAX_BOXES: usize = 4096;
    let mut offset = 0usize;
    while offset < moov_payload.len() {
        *boxes_visited += 1;
        if *boxes_visited > MAX_BOXES {
            summary.corrupt_moov = true;
            return;
        }
        let Some((box_type, hdr, total)) = read_iso_box_header(&moov_payload[offset..]) else {
            summary.corrupt_moov = true;
            return;
        };
        let Some(end) = offset.checked_add(total) else {
            summary.corrupt_moov = true;
            return;
        };
        if end > moov_payload.len() {
            summary.corrupt_moov = true;
            return;
        }
        let payload = &moov_payload[offset + hdr..end];
        match box_type {
            b"trak" | b"mdia" => inspect_iso_bmff_moov(payload, summary, boxes_visited),
            b"hdlr" => {
                // ISO/IEC 14496-12 §8.4.3 HandlerBox: version(1)+flags(3)+pre_defined(4)+handler_type(4)
                if payload.len() >= 12 {
                    match &payload[8..12] {
                        b"soun" => summary.has_audio = true,
                        b"vide" => summary.has_video = true,
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        offset = end;
    }
}

fn inspect_iso_bmff_tracks(bytes: &[u8]) -> IsoBmffTrackSummary {
    const MAX_TOP_BOXES: usize = 512;
    let mut summary = IsoBmffTrackSummary::default();
    let mut offset = 0usize;
    let mut boxes_visited = 0usize;
    while offset < bytes.len() && boxes_visited < MAX_TOP_BOXES {
        boxes_visited += 1;
        let Some((box_type, hdr, total)) = read_iso_box_header(&bytes[offset..]) else {
            break;
        };
        let Some(end) = offset.checked_add(total) else {
            break;
        };
        if end > bytes.len() {
            if box_type == b"moov" {
                summary.saw_moov = true;
                summary.corrupt_moov = true;
            }
            break;
        }
        if box_type == b"moov" {
            summary.saw_moov = true;
            let mut inner_visited = 0usize;
            inspect_iso_bmff_moov(&bytes[offset + hdr..end], &mut summary, &mut inner_visited);
        }
        offset = end;
    }
    summary
}

fn detect_iso_bmff(bytes: &[u8], file_name: &str) -> Option<&'static str> {
    const MAX_FTYP_SCAN_BYTES: usize = 128;
    if bytes.len() < 12 || &bytes[4..8] != b"ftyp" {
        return None;
    }

    let declared_size = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    let ftyp_exceeds_cap = declared_size > MAX_FTYP_SCAN_BYTES;
    let box_end = if declared_size >= 12 {
        declared_size.min(bytes.len()).min(MAX_FTYP_SCAN_BYTES)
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

    // Check image/video container brands before audio brands so `avif` or video codecs can never
    // be disguised behind an `M4A ` brand or `.m4a` extension.
    if brands.iter().any(|b| matches!(*b, b"avif" | b"avis")) {
        return Some("image/avif");
    }

    let has_video_brand = brands.iter().any(|b| {
        matches!(
            *b,
            b"M4V "
                | b"avc1"
                | b"avc2"
                | b"avc3"
                | b"hvc1"
                | b"hev1"
                | b"av01"
                | b"vp09"
                | b"mp4v"
                | b"qt  "
                | b"dby1"
                | b"dvhe"
                | b"dvh1"
        )
    });

    // Fail-closed track inspection: walk `moov -> trak -> mdia -> hdlr` boxes to detect video vs
    // audio-only streams rather than trusting generic `isom`/`mp42` brands by extension alone.
    let tracks = inspect_iso_bmff_tracks(bytes);
    if tracks.has_video || has_video_brand {
        return Some("video/mp4");
    }

    let has_m4a_brand = brands.iter().any(|b| matches!(*b, b"M4A " | b"M4B "));
    let ext_is_m4a = Path::new(file_name)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("m4a") || e.eq_ignore_ascii_case("m4b"));
    let is_mp4_family = has_m4a_brand
        || brands
            .iter()
            .any(|b| matches!(*b, b"isom" | b"mp41" | b"mp42" | b"iso2"));

    if !ftyp_exceeds_cap && is_mp4_family {
        if tracks.saw_moov {
            if !tracks.corrupt_moov
                && tracks.has_audio
                && !tracks.has_video
                && (ext_is_m4a || has_m4a_brand)
            {
                return Some("audio/mp4");
            }
            return Some("video/mp4");
        }
        // Header-only buffer without `moov`: only trust explicit `M4A `/`M4B ` brands, never
        // generic `isom`/`mp42` by filename extension alone.
        if has_m4a_brand {
            return Some("audio/mp4");
        }
    }

    if is_mp4_family {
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
        "audio/wav" => ext == "wav",
        "audio/ogg" => matches!(ext, "ogg" | "oga" | "opus"),
        "audio/flac" => ext == "flac",
        "audio/mpeg" => ext == "mp3",
        "audio/mp4" => matches!(ext, "m4a" | "m4b" | "mp4"),
        "audio/webm" => matches!(ext, "weba" | "webm"),
        "video/webm" => ext == "webm",
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn iso_box(box_type: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let total = (8 + payload.len()) as u32;
        let mut out = Vec::with_capacity(total as usize);
        out.extend_from_slice(&total.to_be_bytes());
        out.extend_from_slice(box_type);
        out.extend_from_slice(payload);
        out
    }

    fn iso_moov_with_handlers(handlers: &[&[u8; 4]]) -> Vec<u8> {
        let mut traks = Vec::new();
        for handler in handlers {
            let mut hdlr_payload = vec![0u8; 12];
            hdlr_payload[8..12].copy_from_slice(*handler);
            let hdlr = iso_box(b"hdlr", &hdlr_payload);
            let mdia = iso_box(b"mdia", &hdlr);
            let trak = iso_box(b"trak", &mdia);
            traks.extend_from_slice(&trak);
        }
        iso_box(b"moov", &traks)
    }

    #[test]
    fn sniffs_isom_branded_m4a_with_soun_track_as_audio_mp4_and_rejects_video_tracks() {
        let mut ftyp_payload = Vec::new();
        ftyp_payload.extend_from_slice(b"isom");
        ftyp_payload.extend_from_slice(&512u32.to_be_bytes());
        ftyp_payload.extend_from_slice(b"isom");
        ftyp_payload.extend_from_slice(b"iso2");
        ftyp_payload.extend_from_slice(b"mp41");
        let ftyp = iso_box(b"ftyp", &ftyp_payload);

        // Real audio-only `.m4a` with `isom` brand + `soun` track handler -> `audio/mp4`.
        let mut audio_m4a = ftyp.clone();
        audio_m4a.extend_from_slice(&iso_moov_with_handlers(&[b"soun"]));
        assert_eq!(sniff_mime_type(&audio_m4a, "voice.m4a").unwrap(), "audio/mp4");
        assert_eq!(sniff_mime_type(&audio_m4a, "clip.mp4").unwrap(), "video/mp4");

        // Spoofed MP4 video (generic `isom` brand, `vide` + `soun` tracks) renamed to `.m4a` -> fail closed!
        let mut spoofed_video = ftyp.clone();
        spoofed_video.extend_from_slice(&iso_moov_with_handlers(&[b"vide", b"soun"]));
        assert!(matches!(
            sniff_mime_type(&spoofed_video, "clip.m4a"),
            Err(MediaError::MimeMismatch { .. })
        ));
        assert_eq!(
            sniff_mime_type(&spoofed_video, "clip.mp4").unwrap(),
            "video/mp4"
        );

        // Header-only generic `isom` without `moov` fails closed to `video/mp4` (never trusts `.m4a` alone).
        assert!(matches!(
            sniff_mime_type(&ftyp, "fake.m4a"),
            Err(MediaError::MimeMismatch { .. })
        ));

        // `M4A ` major brand with `avif` compatible brand must sniff as `image/avif`, not `audio/mp4`.
        let mut disguised_avif = Vec::new();
        disguised_avif.extend_from_slice(b"M4A ");
        disguised_avif.extend_from_slice(&0u32.to_be_bytes());
        disguised_avif.extend_from_slice(b"avif");
        let avif_box = iso_box(b"ftyp", &disguised_avif);
        assert!(matches!(
            sniff_mime_type(&avif_box, "fake.m4a"),
            Err(MediaError::MimeMismatch { detected, .. }) if detected == "image/avif"
        ));

        // Oversized padded `ftyp` (> 128 bytes) hiding `avc1` fails closed to `video/mp4`.
        let mut padded_payload = Vec::new();
        padded_payload.extend_from_slice(b"M4A ");
        padded_payload.extend_from_slice(&0u32.to_be_bytes());
        for _ in 0..32 {
            padded_payload.extend_from_slice(b"isom");
        }
        padded_payload.extend_from_slice(b"avc1");
        let padded_ftyp = iso_box(b"ftyp", &padded_payload);
        assert!(matches!(
            sniff_mime_type(&padded_ftyp, "padded.m4a"),
            Err(MediaError::MimeMismatch { detected, .. }) if detected == "video/mp4"
        ));
    }
}
