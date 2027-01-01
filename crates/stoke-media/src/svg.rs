//! Strict allowlist-based SVG upload policy and XML/CSS sanitizer.

use crate::disk::MediaError;

/// Policy controlling how `image/svg+xml` uploads are handled.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SvgUploadPolicy {
    /// Reject all SVG uploads even if `image/svg+xml` appears in `allowed_mime_types`.
    #[default]
    Reject,
    /// Permit allowlisted SVG uploads only after strict element/attribute/namespace allowlist
    /// validation, XSS/XXE/CSS-escape blocking, and XML comment stripping.
    Sanitize,
}

/// Strictly validates and sanitizes SVG bytes using an explicit element, namespace, and attribute
/// safety allowlist.
///
/// Fails loud on:
/// - NUL bytes, invalid UTF-8, unclosed comments/tags/quotes, or malformed XML names (including
///   HTML5 `/`-delimited tag bypasses such as `<img/onerror=...>` or `<script/src=.../>`).
/// - Any XML declaration (`<!DOCTYPE`, `<!ENTITY`, `<![CDATA[`) or non-`<?xml` processing
///   instruction.
/// - Any element outside the static vector SVG allowlist (blocking `<script>`, `<foreignObject>`,
///   `<iframe>`, `<object>`, `<embed>`, `<image>`, `<feImage>`, `<animate*>`, `<set>`, `<handler>`,
///   HTML elements, etc.).
/// - Non-SVG XML namespaces (only `http://www.w3.org/2000/svg` and `http://www.w3.org/1999/xlink`
///   are permitted).
/// - Event handler attributes (`on*`), `xml:base`, `src`/`poster`/`action`/`formaction`, external
///   `href`/`xlink:href` URLs, dangerous URI schemes (even multi-entity encoded), and CSS
///   backslash escapes (`\`), `@import`, `expression(`, or external `url(...)` references.
pub fn sanitize_svg_bytes(bytes: &[u8]) -> Result<Vec<u8>, MediaError> {
    if bytes.contains(&0) {
        return Err(MediaError::UnsafeSvg("SVG contains NUL bytes".to_owned()));
    }
    let raw = std::str::from_utf8(bytes)
        .map_err(|err| MediaError::UnsafeSvg(format!("SVG is not valid UTF-8: {err}")))?;
    let trimmed = raw.strip_prefix('\u{FEFF}').unwrap_or(raw);

    // Strip XML comments first so split tokens across comments cannot bypass checks.
    let without_comments = strip_xml_comments(trimmed)?;
    let lower_raw = without_comments.to_ascii_lowercase();
    let decoded_lower = decode_xml_entities_recursive(&without_comments).to_ascii_lowercase();

    for candidate in [&lower_raw, &decoded_lower] {
        if candidate.contains("<!doctype") {
            return Err(MediaError::UnsafeSvg(
                "<!DOCTYPE> declarations are forbidden in SVG uploads".to_owned(),
            ));
        }
        if candidate.contains("<!entity") {
            return Err(MediaError::UnsafeSvg(
                "<!ENTITY> declarations are forbidden in SVG uploads".to_owned(),
            ));
        }
        if candidate.contains("<?xml-stylesheet") || candidate.contains("<?import") {
            return Err(MediaError::UnsafeSvg(
                "external XML processing instructions are forbidden in SVG uploads".to_owned(),
            ));
        }
    }

    // Walk every XML tag using a quote-aware scanner so `>` inside quoted attribute values never
    // splits a tag prematurely.
    let mut saw_svg_root = false;
    let mut in_style_element = false;
    let mut style_content_start: Option<usize> = None;
    let mut cursor = 0usize;
    let src = without_comments.as_str();

    while let Some(rel_start) = src[cursor..].find('<') {
        let start = cursor + rel_start;

        let end = find_xml_tag_end(src, start)?;
        let tag_body = &src[start + 1..end];
        let tag_trimmed = tag_body.trim();

        if tag_trimmed.is_empty() {
            return Err(MediaError::UnsafeSvg("empty XML tag `<>`".to_owned()));
        }

        if in_style_element {
            let is_closing = tag_trimmed.starts_with('/');
            if !is_closing {
                return Err(MediaError::UnsafeSvg(
                    "nested elements are forbidden inside `<style>`".to_owned(),
                ));
            }
            let inner = tag_trimmed.strip_prefix('/').unwrap_or("").trim();
            let raw_tag_name = inner
                .split(|c: char| c.is_ascii_whitespace())
                .next()
                .unwrap_or("");
            if !is_valid_xml_qname(raw_tag_name) {
                return Err(MediaError::UnsafeSvg(format!(
                    "invalid XML tag name `{raw_tag_name}`"
                )));
            }
            let local_name = raw_tag_name
                .rsplit_once(':')
                .map_or(raw_tag_name, |(_, local)| local)
                .to_ascii_lowercase();
            let trailing = inner.get(raw_tag_name.len()..).unwrap_or("").trim();
            if local_name != "style" || !trailing.is_empty() {
                return Err(MediaError::UnsafeSvg(
                    "nested elements are forbidden inside `<style>`".to_owned(),
                ));
            }
            if let Some(style_start) = style_content_start.take() {
                validate_css_payload(&src[style_start..start], "<style> element")?;
            }
            in_style_element = false;
            cursor = end + 1;
            continue;
        }

        if tag_trimmed.starts_with('?') {
            if !tag_trimmed.ends_with('?') {
                return Err(MediaError::UnsafeSvg(
                    "malformed XML processing instruction".to_owned(),
                ));
            }
            let pi_inner = tag_trimmed
                .strip_prefix('?')
                .and_then(|s| s.strip_suffix('?'))
                .unwrap_or("")
                .trim();
            let pi_name = pi_inner
                .split(|c: char| c.is_ascii_whitespace())
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            if pi_name != "xml" {
                return Err(MediaError::UnsafeSvg(format!(
                    "disallowed processing instruction `<{tag_trimmed}>`"
                )));
            }
            let pi_attrs = pi_inner.get(pi_name.len()..).unwrap_or("").trim();
            validate_xml_declaration_attributes(pi_attrs)?;
            cursor = end + 1;
            continue;
        }

        if tag_trimmed.starts_with('!') {
            return Err(MediaError::UnsafeSvg(
                "XML declarations/CDATA blocks are forbidden in SVG uploads".to_owned(),
            ));
        }

        let is_closing = tag_trimmed.starts_with('/');
        let is_self_closing = !is_closing && tag_trimmed.ends_with('/');
        let inner = if is_closing {
            tag_trimmed.strip_prefix('/').unwrap_or("").trim()
        } else if is_self_closing {
            tag_trimmed.strip_suffix('/').unwrap_or("").trim()
        } else {
            tag_trimmed
        };

        // Parse tag name strictly up to whitespace, rejecting any `/` or invalid XML name char.
        let raw_tag_name = inner
            .split(|c: char| c.is_ascii_whitespace())
            .next()
            .unwrap_or("");
        if !is_valid_xml_qname(raw_tag_name) {
            return Err(MediaError::UnsafeSvg(format!(
                "invalid XML tag name `{raw_tag_name}`"
            )));
        }

        let local_name = raw_tag_name
            .rsplit_once(':')
            .map_or(raw_tag_name, |(_, local)| local)
            .to_ascii_lowercase();

        if !is_allowed_svg_element(&local_name) {
            return Err(MediaError::UnsafeSvg(format!(
                "disallowed SVG element `<{local_name}>`"
            )));
        }

        if is_closing {
            let trailing = inner.get(raw_tag_name.len()..).unwrap_or("").trim();
            if !trailing.is_empty() {
                return Err(MediaError::UnsafeSvg(format!(
                    "unexpected tokens inside closing tag `</{raw_tag_name}>`"
                )));
            }
            if local_name == "style" {
                in_style_element = false;
            }
        } else {
            if local_name == "svg" {
                saw_svg_root = true;
            }
            let attrs_slice = inner.get(raw_tag_name.len()..).unwrap_or("").trim();
            validate_svg_tag_attributes(attrs_slice)?;
            if local_name == "style" && !is_self_closing {
                in_style_element = true;
                style_content_start = Some(end + 1);
            }
        }

        cursor = end + 1;
    }

    if in_style_element {
        return Err(MediaError::UnsafeSvg(
            "unclosed `<style>` element in SVG".to_owned(),
        ));
    }

    if !saw_svg_root {
        return Err(MediaError::UnsafeSvg(
            "SVG payload does not contain a root `<svg>` element".to_owned(),
        ));
    }

    // Defense-in-depth scan over decoded document text for dangerous URI schemes.
    let collapsed = collapse_ascii_ws_and_controls(&decoded_lower);
    for forbidden in [
        "javascript:",
        "vbscript:",
        "data:text/html",
        "data:image/svg+xml",
        "data:application/xhtml",
        "expression(",
        "@import",
    ] {
        if collapsed.contains(forbidden) {
            return Err(MediaError::UnsafeSvg(format!(
                "forbidden directive `{forbidden}` in SVG content"
            )));
        }
    }

    let cleaned = without_comments.trim().to_owned();
    if cleaned.is_empty() {
        return Err(MediaError::UnsafeSvg(
            "SVG content is empty after sanitization".to_owned(),
        ));
    }

    Ok(cleaned.into_bytes())
}

/// Extracts intrinsic `(width, height)` pixel dimensions from an SVG's root `<svg>` element,
/// checking explicit positive numeric `width`/`height` attributes and falling back to `viewBox`.
#[must_use]
pub fn inspect_svg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    const MAX_HEADER_SCAN_BYTES: usize = 32 * 1024;
    let slice = &bytes[..bytes.len().min(MAX_HEADER_SCAN_BYTES)];
    let raw_text = match std::str::from_utf8(slice) {
        Ok(s) => s,
        Err(err) => std::str::from_utf8(&slice[..err.valid_up_to()]).ok()?,
    };
    let text = skip_svg_xml_prologue(raw_text);
    let lower = text.to_ascii_lowercase();

    let mut search_from = 0usize;
    while let Some(rel) = lower[search_from..].find("<svg") {
        let start = search_from + rel;
        let after = start + 4;
        if let Some(next_ch) = text[after..].chars().next()
            && !(next_ch.is_ascii_whitespace() || next_ch == '>' || next_ch == '/')
        {
            search_from = after;
            continue;
        }
        let end = find_xml_tag_end(text, start).ok()?;
        let tag_attrs = text[after..end].trim_end_matches('/').trim();

        let width_attr = extract_svg_attr(tag_attrs, "width").and_then(parse_svg_px_length);
        let height_attr = extract_svg_attr(tag_attrs, "height").and_then(parse_svg_px_length);
        let viewbox = extract_svg_attr(tag_attrs, "viewBox").and_then(parse_svg_viewbox);

        let (w_f, h_f) = match (width_attr, height_attr, viewbox) {
            (Some(w), Some(h), _) => (w, h),
            (Some(w), None, Some((vb_w, vb_h))) => (w, w * (vb_h / vb_w)),
            (None, Some(h), Some((vb_w, vb_h))) => (h * (vb_w / vb_h), h),
            (None, None, Some((vb_w, vb_h))) => (vb_w, vb_h),
            _ => return None,
        };

        let w = round_svg_dim(w_f)?;
        let h = round_svg_dim(h_f)?;
        return Some((w, h));
    }
    None
}

/// Skips leading UTF-8 BOM, whitespace, XML processing instructions (`<?...?>`),
/// XML comments (`<!--...-->`), and `<!DOCTYPE ...>` declarations before the root `<svg>`.
fn skip_svg_xml_prologue(input: &str) -> &str {
    let mut rest = input.strip_prefix('\u{FEFF}').unwrap_or(input).trim_start();
    loop {
        if let Some(after_pi) = rest.strip_prefix("<?") {
            let Some(end) = after_pi.find("?>") else {
                break;
            };
            rest = after_pi[end + 2..].trim_start();
            continue;
        }
        if let Some(after_comment) = rest.strip_prefix("<!--") {
            let Some(end) = after_comment.find("-->") else {
                break;
            };
            rest = after_comment[end + 3..].trim_start();
            continue;
        }
        if rest
            .get(..9)
            .is_some_and(|head| head.eq_ignore_ascii_case("<!doctype"))
        {
            let bytes = rest.as_bytes();
            let mut in_subset = false;
            let mut found_end = None;
            for (idx, &b) in bytes.iter().enumerate() {
                match b {
                    b'[' => in_subset = true,
                    b']' => in_subset = false,
                    b'>' if !in_subset => {
                        found_end = Some(idx + 1);
                        break;
                    }
                    _ => {}
                }
            }
            if let Some(end) = found_end {
                rest = rest[end..].trim_start();
                continue;
            }
            break;
        }
        break;
    }
    rest
}

fn extract_svg_attr<'a>(attrs: &'a str, target: &str) -> Option<&'a str> {
    let bytes = attrs.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'/'
        {
            i += 1;
        }
        let name = &attrs[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            // Guarantee forward progress even on stray `/` or `=` tokens in malformed SVG tags.
            if i == name_start && i < bytes.len() {
                i += 1;
            }
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let val = if bytes[i] == b'"' || bytes[i] == b'\'' {
            let quote = bytes[i];
            i += 1;
            let val_start = i;
            while i < bytes.len() && bytes[i] != quote {
                i += 1;
            }
            let v = &attrs[val_start..i];
            if i < bytes.len() {
                i += 1;
            }
            v
        } else {
            let val_start = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'/' {
                i += 1;
            }
            &attrs[val_start..i]
        };
        if !name.is_empty() && name.eq_ignore_ascii_case(target) {
            return Some(val.trim());
        }
    }
    None
}

fn parse_svg_px_length(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.ends_with('%') {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let (num_str, scale) = if let Some(s) = lower.strip_suffix("px") {
        (s.trim(), 1.0)
    } else if let Some(s) = lower.strip_suffix("pt") {
        // CSS absolute unit: 1pt = 96/72 px
        (s.trim(), 96.0 / 72.0)
    } else if let Some(s) = lower.strip_suffix("pc") {
        // 1pc = 16 px
        (s.trim(), 16.0)
    } else if let Some(s) = lower.strip_suffix("in") {
        (s.trim(), 96.0)
    } else if let Some(s) = lower.strip_suffix("cm") {
        (s.trim(), 96.0 / 2.54)
    } else if let Some(s) = lower.strip_suffix("mm") {
        (s.trim(), 96.0 / 25.4)
    } else {
        (trimmed, 1.0)
    };
    let v: f64 = num_str.parse().ok()?;
    let px = v * scale;
    (px.is_finite() && px > 0.0 && px <= 65_535.0).then_some(px)
}

fn parse_svg_viewbox(raw: &str) -> Option<(f64, f64)> {
    let nums: Vec<f64> = raw
        .split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .map(str::parse::<f64>)
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    if nums.len() != 4 {
        return None;
    }
    let (w, h) = (nums[2], nums[3]);
    (w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 && w <= 65_535.0 && h <= 65_535.0)
        .then_some((w, h))
}

fn round_svg_dim(v: f64) -> Option<u32> {
    if !v.is_finite() || v <= 0.0 || v > 65_535.0 {
        return None;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let rounded = v.round() as u32;
    (rounded > 0).then_some(rounded)
}

/// Finds the closing `>` of an XML tag starting at `start`, respecting single- and double-quoted
/// attribute values and rejecting stray `<` or unterminated quotes/tags.
fn find_xml_tag_end(src: &str, start: usize) -> Result<usize, MediaError> {
    let bytes = src.as_bytes();
    let mut quote: Option<u8> = None;
    let mut i = start + 1;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) => {
                if b == q {
                    quote = None;
                }
            }
            None => match b {
                b'"' | b'\'' => quote = Some(b),
                b'>' => return Ok(i),
                b'<' => {
                    return Err(MediaError::UnsafeSvg(
                        "unexpected `<` inside XML tag".to_owned(),
                    ));
                }
                _ => {}
            },
        }
        i += 1;
    }
    if quote.is_some() {
        Err(MediaError::UnsafeSvg(
            "unterminated quoted attribute in XML tag".to_owned(),
        ))
    } else {
        Err(MediaError::UnsafeSvg(
            "malformed unclosed XML tag".to_owned(),
        ))
    }
}

fn strip_xml_comments(input: &str) -> Result<String, MediaError> {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = rest.find("<!--") {
        out.push_str(&rest[..idx]);
        let after = &rest[idx + 4..];
        let Some(end) = after.find("-->") else {
            return Err(MediaError::UnsafeSvg(
                "unclosed XML comment in SVG".to_owned(),
            ));
        };
        rest = &after[end + 3..];
    }
    out.push_str(rest);
    Ok(out)
}

/// Strict XML QName check (`local` or `prefix:local`), rejecting `/`, `=`, quotes, and whitespace.
fn is_valid_xml_qname(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let mut parts = name.split(':');
    let first = parts.next().unwrap_or("");
    if !is_valid_xml_ncname(first) {
        return false;
    }
    match parts.next() {
        None => true,
        Some(second) => is_valid_xml_ncname(second) && parts.next().is_none(),
    }
}

fn is_valid_xml_ncname(part: &str) -> bool {
    let mut bytes = part.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return false;
    }
    bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// Explicit allowlist of static vector SVG elements (no scripts, foreignObject, frames, images,
/// SMIL animations, or embedded HTML).
fn is_allowed_svg_element(local_name: &str) -> bool {
    matches!(
        local_name,
        "svg"
            | "g"
            | "defs"
            | "symbol"
            | "use"
            | "title"
            | "desc"
            | "metadata"
            | "path"
            | "circle"
            | "ellipse"
            | "rect"
            | "line"
            | "polyline"
            | "polygon"
            | "text"
            | "tspan"
            | "textpath"
            | "lineargradient"
            | "radialgradient"
            | "stop"
            | "clippath"
            | "mask"
            | "pattern"
            | "filter"
            | "fegaussianblur"
            | "feoffset"
            | "femerge"
            | "femergenode"
            | "feblend"
            | "fecolormatrix"
            | "fecomposite"
            | "fedropshadow"
            | "feflood"
            | "femorphology"
            | "feturbulence"
            | "marker"
            | "view"
            | "switch"
            | "a"
            | "style"
    )
}

fn validate_xml_declaration_attributes(attrs: &str) -> Result<(), MediaError> {
    for (name, _val) in parse_xml_attributes(attrs)? {
        if !matches!(name.as_str(), "version" | "encoding" | "standalone") {
            return Err(MediaError::UnsafeSvg(format!(
                "disallowed XML declaration attribute `{name}`"
            )));
        }
    }
    Ok(())
}

fn validate_svg_tag_attributes(attrs: &str) -> Result<(), MediaError> {
    for (attr_name, attr_value) in parse_xml_attributes(attrs)? {
        let attr_local = attr_name
            .rsplit_once(':')
            .map_or(attr_name.as_str(), |(_, local)| local);

        // Reject all `on*` inline event handler attributes (e.g. `onload`, `onclick`, `onerror`).
        if attr_local.len() >= 3 && attr_local.starts_with("on") {
            return Err(MediaError::UnsafeSvg(format!(
                "inline event handler attribute `{attr_name}` is forbidden"
            )));
        }

        // Reject attributes that load external resources or redirect base resolution.
        if matches!(
            attr_name.as_str(),
            "xml:base" | "src" | "poster" | "action" | "formaction" | "srcdoc" | "srcset" | "ping"
        ) || matches!(
            attr_local,
            "base" | "src" | "poster" | "action" | "formaction" | "srcdoc" | "srcset" | "ping"
        ) {
            return Err(MediaError::UnsafeSvg(format!(
                "attribute `{attr_name}` is forbidden in SVG uploads"
            )));
        }

        let decoded_val = decode_xml_entities_recursive(&attr_value);
        let decoded_trimmed = decoded_val.trim();

        // Restrict XML namespaces strictly to SVG and XLink (blocks `xmlns:xhtml`, etc.).
        if attr_name == "xmlns" || attr_name.starts_with("xmlns:") {
            if !matches!(
                decoded_trimmed,
                "http://www.w3.org/2000/svg" | "http://www.w3.org/1999/xlink"
            ) {
                return Err(MediaError::UnsafeSvg(format!(
                    "disallowed XML namespace `{decoded_trimmed}` on `{attr_name}`"
                )));
            }
            continue;
        }

        let collapsed = collapse_ascii_ws_and_controls(&decoded_trimmed.to_ascii_lowercase());
        for forbidden in [
            "javascript:",
            "vbscript:",
            "data:text/html",
            "data:image/svg+xml",
            "data:application/xhtml",
        ] {
            if collapsed.contains(forbidden) {
                return Err(MediaError::UnsafeSvg(format!(
                    "attribute `{attr_name}` contains forbidden URI scheme `{forbidden}`"
                )));
            }
        }

        // Restrict `href` / `xlink:href` to internal `#fragment` references only.
        if attr_local == "href" && !decoded_trimmed.is_empty() && !decoded_trimmed.starts_with('#')
        {
            return Err(MediaError::UnsafeSvg(format!(
                "external `{attr_name}` URLs are forbidden in SVG uploads"
            )));
        }

        // Inspect inline `style` attributes and presentation attributes that accept `url(...)`.
        if attr_local == "style" {
            validate_css_payload(decoded_trimmed, "style attribute")?;
        } else {
            let is_css_presentation_attr = matches!(
                attr_local,
                "fill"
                    | "stroke"
                    | "filter"
                    | "clip-path"
                    | "mask"
                    | "marker"
                    | "marker-start"
                    | "marker-mid"
                    | "marker-end"
                    | "cursor"
                    | "color"
                    | "stop-color"
                    | "flood-color"
                    | "lighting-color"
                    | "background"
                    | "background-image"
            );
            if is_css_presentation_attr {
                validate_css_payload(decoded_trimmed, &attr_name)?;
            } else if has_external_css_url(&decoded_trimmed.to_ascii_lowercase()) {
                return Err(MediaError::UnsafeSvg(format!(
                    "external `url(...)` reference in `{attr_name}` is forbidden"
                )));
            }
        }
    }

    Ok(())
}

/// Strictly parses XML attributes (`name="value"` or `name='value'`), rejecting malformed tokens,
/// unquoted attribute values, duplicate slashes, or invalid XML attribute names.
fn parse_xml_attributes(attrs: &str) -> Result<Vec<(String, String)>, MediaError> {
    let bytes = attrs.as_bytes();
    let mut i = 0;
    let mut parsed = Vec::new();

    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }

        let name_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' {
            i += 1;
        }
        let raw_name = &attrs[name_start..i];
        if !is_valid_xml_qname(raw_name) {
            return Err(MediaError::UnsafeSvg(format!(
                "invalid XML attribute name `{raw_name}`"
            )));
        }

        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }

        if i >= bytes.len() || bytes[i] != b'=' {
            return Err(MediaError::UnsafeSvg(format!(
                "attribute `{raw_name}` must have a quoted value"
            )));
        }
        i += 1;

        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || (bytes[i] != b'"' && bytes[i] != b'\'') {
            return Err(MediaError::UnsafeSvg(format!(
                "attribute `{raw_name}` value must be quoted"
            )));
        }
        let quote = bytes[i];
        i += 1;
        let val_start = i;
        while i < bytes.len() && bytes[i] != quote {
            i += 1;
        }
        if i >= bytes.len() {
            return Err(MediaError::UnsafeSvg(format!(
                "unterminated attribute value for `{raw_name}`"
            )));
        }
        let value = attrs[val_start..i].to_owned();
        i += 1;

        // Require whitespace or end-of-slice between consecutive attributes.
        if i < bytes.len() && !bytes[i].is_ascii_whitespace() {
            return Err(MediaError::UnsafeSvg(format!(
                "missing whitespace after attribute `{raw_name}`"
            )));
        }

        parsed.push((raw_name.to_ascii_lowercase(), value));
    }

    Ok(parsed)
}

/// Validates CSS inside `<style>` elements and `style="..."` attributes.
///
/// Rejects CSS backslash escapes (`\`) and CSS comments (`/*`, `*/`) unconditionally so
/// `u\72 l(...)`, `@\69 mport`, quote-embedded `"/*"`, or `red/**/url(...)` token splicing
/// cannot obfuscate or blind forbidden directive detection. Blocks `@import`, `expression(`,
/// `image-set(`, `cross-fade(`, `src(`, dangerous URI schemes, and any `url(...)` not targeting
/// an internal `#fragment`.
fn validate_css_payload(raw_css: &str, context: &str) -> Result<(), MediaError> {
    let decoded = decode_xml_entities_recursive(raw_css);
    if decoded.contains('\\') {
        return Err(MediaError::UnsafeSvg(format!(
            "CSS backslash escapes are forbidden in {context}"
        )));
    }
    if decoded.contains("/*") || decoded.contains("*/") {
        return Err(MediaError::UnsafeSvg(format!(
            "CSS comments are forbidden in {context}"
        )));
    }
    let lower = decoded.to_ascii_lowercase();
    let collapsed = collapse_ascii_ws_and_controls(&lower);
    for forbidden in [
        "@import",
        "expression(",
        "javascript:",
        "vbscript:",
        "data:",
        "behavior:",
        "-moz-binding",
        "image-set(",
        "-webkit-image-set(",
        "cross-fade(",
        "src(",
        "http://",
        "https://",
    ] {
        if collapsed.contains(forbidden) {
            return Err(MediaError::UnsafeSvg(format!(
                "forbidden CSS directive `{forbidden}` in {context}"
            )));
        }
    }
    if has_external_css_url(&lower) || has_external_css_url(&collapsed) {
        return Err(MediaError::UnsafeSvg(format!(
            "external CSS `url(...)` reference is forbidden in {context}"
        )));
    }
    Ok(())
}

fn has_external_css_url(lower: &str) -> bool {
    let bytes = lower.as_bytes();
    let mut i = 0;
    while i + 3 < bytes.len() {
        if &bytes[i..i + 3] == b"url" {
            // Ensure `url` is not the suffix of an identifier like `curl(`.
            let preceded_by_ident = i > 0
                && (bytes[i - 1].is_ascii_alphanumeric()
                    || bytes[i - 1] == b'_'
                    || bytes[i - 1] == b'-');
            if !preceded_by_ident {
                let mut j = i + 3;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == b'(' {
                    let after = lower[j + 1..].trim_start();
                    let target = after.trim_start_matches(['"', '\'']).trim_start();
                    if !target.starts_with('#') {
                        return true;
                    }
                }
            }
        }
        i += 1;
    }
    false
}

fn collapse_ascii_ws_and_controls(input: &str) -> String {
    input
        .chars()
        .filter(|c| !c.is_ascii_whitespace() && !c.is_control())
        .collect()
}

fn decode_xml_entities_recursive(input: &str) -> String {
    let mut current = decode_xml_entities(input);
    for _ in 0..2 {
        let next = decode_xml_entities(&current);
        if next == current {
            break;
        }
        current = next;
    }
    current
}

/// Decodes XML named and numeric character entities in strict `O(N)` time.
///
/// Scanning only valid entity characters (`[A-Za-z0-9#]`, which cannot include `&`) visits every
/// input byte at most once (eliminating `O(N^2)` DoS on repeated `&` floods) while still decoding
/// arbitrary zero-padded XML 1.0 numeric character references like `&#0000000000000000105;`.
fn decode_xml_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after_amp = &rest[amp + 1..];
        let bytes = after_amp.as_bytes();
        let mut j = 0;
        while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'#') {
            j += 1;
        }
        if j > 0 && bytes.get(j) == Some(&b';') {
            let entity = &after_amp[..j];
            if let Some(decoded_char) = decode_single_entity(entity) {
                out.push(decoded_char);
                rest = &after_amp[j + 1..];
                continue;
            }
        }
        out.push('&');
        out.push_str(&after_amp[..j]);
        rest = &after_amp[j..];
    }
    out.push_str(rest);
    out
}

fn decode_single_entity(entity: &str) -> Option<char> {
    if let Some(hex) = entity.strip_prefix("#x").or_else(|| entity.strip_prefix("#X")) {
        let trimmed = hex.trim_start_matches('0');
        let code = if trimmed.is_empty() {
            0
        } else {
            u32::from_str_radix(trimmed, 16).ok()?
        };
        return char::from_u32(code);
    }
    if let Some(dec) = entity.strip_prefix('#') {
        let trimmed = dec.trim_start_matches('0');
        let code = if trimmed.is_empty() {
            0
        } else {
            trimmed.parse::<u32>().ok()?
        };
        return char::from_u32(code);
    }
    match entity.to_ascii_lowercase().as_str() {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "colon" => Some(':'),
        "tab" => Some('\t'),
        "newline" => Some('\n'),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_nested_elements_inside_style_tag_bypass() {
        let payload = br#"<svg xmlns="http://www.w3.org/2000/svg"><style><g/>rect { fill: url(https://evil.com/exfil); } @\69mport "https://evil.com/x.css";</style></svg>"#;
        let err = sanitize_svg_bytes(payload).expect_err("nested tag inside <style> must be rejected");
        assert!(
            matches!(err, MediaError::UnsafeSvg(_)),
            "expected UnsafeSvg error, got: {err:?}"
        );
    }

    #[test]
    fn rejects_css_backslash_escape_in_presentation_attributes() {
        let payload = br#"<svg xmlns="http://www.w3.org/2000/svg"><rect fill="u\72l(https://evil.com/leak)" width="10" height="10"/></svg>"#;
        let err = sanitize_svg_bytes(payload)
            .expect_err("CSS backslash escape in fill attribute must be rejected");
        assert!(
            matches!(err, MediaError::UnsafeSvg(_)),
            "expected UnsafeSvg error, got: {err:?}"
        );
    }

    #[test]
    fn inspect_svg_dimensions_handles_malformed_slashes_comments_and_css_units() {
        // P0 regression: stray `/` outside quotes inside `<svg ...>` must terminate cleanly, never hang.
        assert_eq!(
            inspect_svg_dimensions(br#"<svg / viewBox="0 0 100 50"></svg>"#),
            Some((100, 50))
        );
        assert_eq!(inspect_svg_dimensions(br#"<svg a/b></svg>"#), None);
        assert_eq!(inspect_svg_dimensions(br#"<svg / / / width="40" height="20">"#), Some((40, 20)));

        // Leading XML comments mentioning `<svg>` must not shadow the real root `<svg>`.
        let commented = br#"<!-- Generated <svg width="999" height="999"> preview -->
<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 48"><rect width="120" height="48"/></svg>"#;
        assert_eq!(inspect_svg_dimensions(commented), Some((120, 48)));

        // Mixed-case `Px` and CSS absolute units (`pt` at 96 DPI: 24pt = 32px).
        assert_eq!(
            inspect_svg_dimensions(br#"<svg width="100Px" height="50Px"></svg>"#),
            Some((100, 50))
        );
        assert_eq!(
            inspect_svg_dimensions(br#"<svg width="24pt" height="12pt"></svg>"#),
            Some((32, 16))
        );
    }

    #[test]
    fn decode_xml_entities_handles_massive_ampersand_input_in_linear_time() {
        let mut payload = b"<svg xmlns=\"http://www.w3.org/2000/svg\"><desc>".to_vec();
        payload.extend(std::iter::repeat_n(b'&', 512 * 1024));
        payload.extend_from_slice(b"</desc></svg>");

        let start = std::time::Instant::now();
        let cleaned = sanitize_svg_bytes(&payload).expect("valid SVG with text ampersands");
        assert!(!cleaned.is_empty());
        assert!(
            start.elapsed() < std::time::Duration::from_secs(2),
            "SVG entity decoding took too long ({:?}); possible quadratic blowup",
            start.elapsed()
        );
    }

    #[test]
    fn rejects_css_image_set_and_cross_fade_external_urls() {
        for payload in [
            br#"<svg xmlns="http://www.w3.org/2000/svg"><style>rect{fill:image-set("https://evil.example/px.png" 1x)}</style><rect width="10" height="10"/></svg>"#.as_slice(),
            br#"<svg xmlns="http://www.w3.org/2000/svg"><style>rect{fill:-webkit-image-set("https://evil.example/px.png" 1x)}</style><rect width="10" height="10"/></svg>"#.as_slice(),
            br#"<svg xmlns="http://www.w3.org/2000/svg"><style>rect{fill:cross-fade("https://evil.example/a.png", "https://evil.example/b.png")}</style><rect width="10" height="10"/></svg>"#.as_slice(),
            br#"<svg xmlns="http://www.w3.org/2000/svg"><rect style="background-image:image-set('https://evil.example/px.png' 1x)" width="10" height="10"/></svg>"#.as_slice(),
            br#"<svg xmlns="http://www.w3.org/2000/svg"><rect mask="image-set('//evil.example/px.png' 1x)" width="10" height="10"/></svg>"#.as_slice(),
            br#"<svg xmlns="http://www.w3.org/2000/svg"><style>@&#0000000000000000105;mport "//evil.example/x.css";</style><rect width="10" height="10"/></svg>"#.as_slice(),
            br#"<svg xmlns="http://www.w3.org/2000/svg"><style>rect{fill:&#0000000000000000117;rl(//evil.example/px)}</style><rect width="10" height="10"/></svg>"#.as_slice(),
            // Quoted `/*` must never blind downstream CSS checks, and `/**/` must never splice tokens.
            br#"<svg xmlns="http://www.w3.org/2000/svg"><style>.a{content:"/*"}rect{fill:url("https://evil.example/exfil")}</style><rect width="10" height="10"/></svg>"#.as_slice(),
            br#"<svg xmlns="http://www.w3.org/2000/svg"><rect style="content:'/*';fill:url(https://evil.example/px)" width="10" height="10"/></svg>"#.as_slice(),
            br#"<svg xmlns="http://www.w3.org/2000/svg"><style>rect{background:red/**/url(//evil.example/px.png)}</style><rect width="10" height="10"/></svg>"#.as_slice(),
        ] {
            let err = sanitize_svg_bytes(payload)
                .expect_err("CSS image-set/cross-fade external URL must be rejected");
            assert!(
                matches!(err, MediaError::UnsafeSvg(_)),
                "expected UnsafeSvg error, got: {err:?}"
            );
        }
    }
}
