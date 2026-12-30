//! Bounded submission request parser for JSON, URL-encoded, and RFC 7578 multipart payloads.

use std::collections::{HashMap, HashSet};

use indexmap::IndexMap;
use laravel::axum::body::to_bytes;
use laravel::http::header::CONTENT_TYPE;
use laravel::http::{Request, StatusCode};
use serde_json::Value as JsonValue;
use stoke_core::models::FormConfig;

/// Maximum URL-encoded or JSON body size accepted by public form submission endpoints (2 MiB).
pub(crate) const MAX_NON_MULTIPART_FORM_BYTES: usize = 2 * 1024 * 1024;

/// Maximum body size accepted on `Precognition: true` blur-validation requests (64 KiB).
pub(crate) const MAX_PRECOGNITION_BODY_BYTES: usize = 64 * 1024;

/// Maximum total number of multipart parts processed on a single form submission.
const MAX_MULTIPART_PARTS: usize = 128;

pub(crate) struct ParsedSubmissionBody {
    pub raw_fields: IndexMap<String, Vec<String>>,
    pub nested_fields: HashMap<String, IndexMap<String, Vec<String>>>,
    pub files: Vec<RawUploadedPart>,
    pub token: Option<String>,
    pub redirect: Option<String>,
    pub honeypot_value: Option<String>,
    pub captcha_response: Option<String>,
}

pub(crate) struct RawUploadedPart {
    pub field_handle: String,
    pub filename: String,
    pub bytes: Vec<u8>,
}

pub(crate) async fn parse_submission_request(
    request: Request,
    form: &FormConfig,
    max_multipart_bytes: usize,
    allowed_file_fields: Option<&HashSet<String>>,
    is_precognitive: bool,
) -> Result<ParsedSubmissionBody, (StatusCode, String)> {
    let raw_ct = request
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let ct = raw_ct.to_ascii_lowercase();

    let mut raw_fields: IndexMap<String, Vec<String>> = IndexMap::new();
    let mut nested_fields: HashMap<String, IndexMap<String, Vec<String>>> = HashMap::new();
    let mut files: Vec<RawUploadedPart> = Vec::new();
    let mut token: Option<String> = None;
    let mut redirect: Option<String> = None;
    let mut honeypot_value: Option<String> = None;
    let mut captcha_response: Option<String> = None;

    let hp_name = form.spam.honeypot_field.as_str();
    let non_mp_limit = if is_precognitive {
        MAX_PRECOGNITION_BODY_BYTES
    } else {
        MAX_NON_MULTIPART_FORM_BYTES
    };

    if ct.starts_with("application/json") {
        let body = to_bytes(request.into_http().into_body(), non_mp_limit)
            .await
            .map_err(|_| (StatusCode::PAYLOAD_TOO_LARGE, "Request body too large.".to_owned()))?;
        let parsed: JsonValue = serde_json::from_slice(&body)
            .map_err(|_| (StatusCode::BAD_REQUEST, "Malformed JSON payload.".to_owned()))?;
        let Some(obj) = parsed.as_object() else {
            return Err((StatusCode::BAD_REQUEST, "Expected JSON object payload.".to_owned()));
        };
        for (k, v) in obj {
            if k == "_stoke_form_sig" {
                token = v.as_str().map(str::to_owned);
            } else if k == "_stoke_redirect" {
                redirect = v.as_str().map(str::to_owned);
            } else if k == hp_name {
                honeypot_value = json_scalar_to_string(v);
            } else if matches!(
                k.as_str(),
                "cf-turnstile-response" | "h-captcha-response" | "altcha" | "_captcha_token"
            ) {
                if let Some(s) = v.as_str().filter(|s| !s.trim().is_empty()) {
                    captcha_response = Some(s.to_owned());
                }
            } else if let Some(inner) = v.as_object() {
                let entry = nested_fields.entry(k.clone()).or_default();
                for (ck, cv) in inner {
                    insert_json_field_values(entry, ck, cv);
                }
            } else {
                insert_json_field_values(&mut raw_fields, k, v);
            }
        }
    } else if ct.starts_with("multipart/form-data") {
        let boundary = extract_multipart_boundary(&raw_ct).ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                "Missing multipart boundary parameter.".to_owned(),
            )
        })?;
        let body = to_bytes(request.into_http().into_body(), max_multipart_bytes)
            .await
            .map_err(|_| {
                (
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "Uploaded form payload exceeded limit.".to_owned(),
                )
            })?;

        parse_multipart_parts(
            &body,
            &boundary,
            hp_name,
            allowed_file_fields,
            is_precognitive,
            &mut raw_fields,
            &mut nested_fields,
            &mut files,
            &mut token,
            &mut redirect,
            &mut honeypot_value,
            &mut captcha_response,
        )?;
    } else {
        let body = to_bytes(request.into_http().into_body(), non_mp_limit)
            .await
            .map_err(|_| (StatusCode::PAYLOAD_TOO_LARGE, "Request body too large.".to_owned()))?;
        for (k, v) in url::form_urlencoded::parse(&body) {
            route_form_kv(
                &k,
                v.into_owned(),
                hp_name,
                &mut raw_fields,
                &mut nested_fields,
                &mut token,
                &mut redirect,
                &mut honeypot_value,
                &mut captcha_response,
            );
        }
    }

    Ok(ParsedSubmissionBody {
        raw_fields,
        nested_fields,
        files,
        token,
        redirect,
        honeypot_value,
        captcha_response,
    })
}

fn extract_multipart_boundary(content_type: &str) -> Option<String> {
    for part in content_type.split(';').skip(1) {
        let trimmed = part.trim();
        if let Some((k, v)) = trimmed.split_once('=')
            && k.trim().eq_ignore_ascii_case("boundary")
        {
            let cleaned = v.trim().trim_matches('"').trim();
            if !cleaned.is_empty() && cleaned.len() <= 200 {
                return Some(cleaned.to_owned());
            }
        }
    }
    None
}

/// Finds the next valid RFC 7578 delimiter `--{boundary}` anchored at line start AND terminated
/// by `\r\n`, `\n`, `--`, or EOF (preventing binary file bytes containing `\n--{boundary}foo`
/// from splitting a part mid-payload).
fn find_next_delimiter(body: &[u8], delim: &[u8], from: usize) -> Option<(usize, bool)> {
    let mut cursor = from;
    while cursor + delim.len() <= body.len() {
        let rel = find_subsequence(&body[cursor..], delim)?;
        let pos = cursor + rel;
        let line_anchored = pos == 0 || body[pos - 1] == b'\n';
        let after = pos + delim.len();
        let valid_terminator = if after >= body.len() {
            Some(false)
        } else if body[after..].starts_with(b"--") {
            Some(true)
        } else if body[after..].starts_with(b"\r\n") || body[after] == b'\n' {
            Some(false)
        } else {
            None
        };
        if line_anchored && let Some(is_closing) = valid_terminator {
            return Some((pos, is_closing));
        }
        cursor = pos + 1;
    }
    None
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn parse_multipart_parts(
    body: &[u8],
    boundary: &str,
    hp_name: &str,
    allowed_file_fields: Option<&HashSet<String>>,
    is_precognitive: bool,
    raw_fields: &mut IndexMap<String, Vec<String>>,
    nested_fields: &mut HashMap<String, IndexMap<String, Vec<String>>>,
    files: &mut Vec<RawUploadedPart>,
    token: &mut Option<String>,
    redirect: &mut Option<String>,
    honeypot_value: &mut Option<String>,
    captcha_response: &mut Option<String>,
) -> Result<(), (StatusCode, String)> {
    let delim = format!("--{boundary}");
    let delim_bytes = delim.as_bytes();

    let Some((mut cur_pos, mut cur_is_closing)) = find_next_delimiter(body, delim_bytes, 0) else {
        return Err((
            StatusCode::BAD_REQUEST,
            "Malformed multipart form body.".to_owned(),
        ));
    };

    let mut saw_any_delimiter_pair = false;
    let mut parts_seen = 0usize;

    while !cur_is_closing {
        let start_after_delim = cur_pos + delim_bytes.len();
        let Some((next_pos, next_is_closing)) =
            find_next_delimiter(body, delim_bytes, start_after_delim)
        else {
            break;
        };
        saw_any_delimiter_pair = true;
        parts_seen += 1;
        if parts_seen > MAX_MULTIPART_PARTS {
            return Err((
                StatusCode::PAYLOAD_TOO_LARGE,
                "Too many multipart fields.".to_owned(),
            ));
        }

        let mut part = &body[start_after_delim..next_pos];
        if let Some(stripped) = part.strip_prefix(b"\r\n") {
            part = stripped;
        } else if let Some(stripped) = part.strip_prefix(b"\n") {
            part = stripped;
        }
        if let Some(stripped) = part.strip_suffix(b"\r\n") {
            part = stripped;
        } else if let Some(stripped) = part.strip_suffix(b"\n") {
            part = stripped;
        }

        cur_pos = next_pos;
        cur_is_closing = next_is_closing;

        let (header_bytes, value_bytes) = if let Some(idx) = find_subsequence(part, b"\r\n\r\n") {
            (&part[..idx], &part[idx + 4..])
        } else if let Some(idx) = find_subsequence(part, b"\n\n") {
            (&part[..idx], &part[idx + 2..])
        } else {
            continue;
        };

        let header_str = std::str::from_utf8(header_bytes).unwrap_or("");
        let (field_name, filename) = parse_content_disposition(header_str);
        let Some(raw_name) = field_name.filter(|s| !s.is_empty()) else {
            continue;
        };

        if let Some(fname) = filename {
            let clean_name = raw_name.strip_suffix("[]").unwrap_or(&raw_name).to_owned();
            if fname.trim().is_empty() {
                continue;
            }
            if is_precognitive {
                // Record only filename (zero byte buffering) during Precognition blur validation.
                raw_fields
                    .entry(clean_name)
                    .or_default()
                    .push(fname);
                continue;
            }
            // Discard uploaded bytes for unknown/non-File fields without allocating a clone.
            if let Some(allowed) = allowed_file_fields
                && !allowed.contains(&clean_name)
            {
                continue;
            }
            files.push(RawUploadedPart {
                field_handle: clean_name,
                filename: fname,
                bytes: value_bytes.to_vec(),
            });
            continue;
        }

        let text = std::str::from_utf8(value_bytes)
            .map_err(|_| (StatusCode::BAD_REQUEST, "Invalid UTF-8 form field.".to_owned()))?
            .to_owned();
        route_form_kv(
            &raw_name,
            text,
            hp_name,
            raw_fields,
            nested_fields,
            token,
            redirect,
            honeypot_value,
            captcha_response,
        );
    }

    if !saw_any_delimiter_pair {
        return Err((
            StatusCode::BAD_REQUEST,
            "Malformed multipart form body.".to_owned(),
        ));
    }

    Ok(())
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    let first = needle[0];
    let mut offset = 0usize;
    let limit = haystack.len() - needle.len();
    while offset <= limit {
        let rel = haystack[offset..=limit].iter().position(|&b| b == first)?;
        let idx = offset + rel;
        if &haystack[idx..idx + needle.len()] == needle {
            return Some(idx);
        }
        offset = idx + 1;
    }
    None
}

fn parse_content_disposition(headers: &str) -> (Option<String>, Option<String>) {
    let mut name = None;
    let mut filename = None;
    for line in headers.lines() {
        let Some((h_name, h_val)) = line.split_once(':') else {
            continue;
        };
        if !h_name.trim().eq_ignore_ascii_case("content-disposition") {
            continue;
        }
        for param in h_val.split(';').skip(1) {
            let Some((k, v)) = param.trim().split_once('=') else {
                continue;
            };
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().trim_matches('"').to_owned();
            if key == "name" {
                name = Some(val);
            } else if key == "filename" {
                filename = Some(val);
            }
        }
    }
    (name, filename)
}

#[allow(clippy::too_many_arguments)]
fn route_form_kv(
    raw_key: &str,
    val: String,
    hp_name: &str,
    raw_fields: &mut IndexMap<String, Vec<String>>,
    nested_fields: &mut HashMap<String, IndexMap<String, Vec<String>>>,
    token: &mut Option<String>,
    redirect: &mut Option<String>,
    honeypot_value: &mut Option<String>,
    captcha_response: &mut Option<String>,
) {
    if raw_key == "_stoke_form_sig" {
        *token = Some(val);
        return;
    }
    if raw_key == "_stoke_redirect" {
        *redirect = Some(val);
        return;
    }
    if raw_key == hp_name {
        *honeypot_value = Some(val);
        return;
    }
    if matches!(
        raw_key,
        "cf-turnstile-response" | "h-captcha-response" | "altcha" | "_captcha_token"
    ) {
        if !val.trim().is_empty() {
            *captcha_response = Some(val);
        }
        return;
    }

    if let Some((parent, rest)) = raw_key.split_once('[')
        && let Some(child_raw) = rest.strip_suffix(']').or_else(|| rest.strip_suffix("][]"))
        && !parent.is_empty()
        && !child_raw.is_empty()
    {
        nested_fields
            .entry(parent.to_owned())
            .or_default()
            .entry(child_raw.to_owned())
            .or_default()
            .push(val);
        return;
    }

    let clean_key = raw_key.strip_suffix("[]").unwrap_or(raw_key);
    raw_fields
        .entry(clean_key.to_owned())
        .or_default()
        .push(val);
}

fn insert_json_field_values(
    target: &mut IndexMap<String, Vec<String>>,
    key: &str,
    val: &JsonValue,
) {
    let clean = key.strip_suffix("[]").unwrap_or(key).to_owned();
    match val {
        JsonValue::Null => {}
        JsonValue::Array(arr) => {
            let vals: Vec<String> = arr.iter().filter_map(json_scalar_to_string).collect();
            target.insert(clean, vals);
        }
        other => {
            if let Some(s) = json_scalar_to_string(other) {
                target.entry(clean).or_default().push(s);
            }
        }
    }
}

fn json_scalar_to_string(v: &JsonValue) -> Option<String> {
    match v {
        JsonValue::String(s) => Some(s.clone()),
        JsonValue::Number(n) => Some(n.to_string()),
        JsonValue::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multipart_parser_ignores_midline_boundary_and_keeps_empty_named_file() {
        let boundary = "StokeBnd";
        let payload = concat!(
            "--StokeBnd\r\n",
            "Content-Disposition: form-data; name=\"message\"\r\n\r\n",
            "Line with --StokeBnd inside text\r\n",
            "--StokeBnd\r\n",
            "Content-Disposition: form-data; name=\"doc\"; filename=\"empty.pdf\"\r\n\r\n",
            "\r\n",
            "--StokeBnd--\r\n",
        );
        let mut raw = IndexMap::new();
        let mut nested = HashMap::new();
        let mut files = Vec::new();
        let (mut tok, mut redir, mut hp, mut cap) = (None, None, None, None);

        parse_multipart_parts(
            payload.as_bytes(),
            boundary,
            "_hp_website",
            None,
            false,
            &mut raw,
            &mut nested,
            &mut files,
            &mut tok,
            &mut redir,
            &mut hp,
            &mut cap,
        )
        .unwrap();

        assert_eq!(
            raw.get("message").and_then(|v| v.first()).map(String::as_str),
            Some("Line with --StokeBnd inside text")
        );
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].filename, "empty.pdf");
        assert!(files[0].bytes.is_empty());
    }

    #[test]
    fn multipart_parser_rejects_excessive_parts_early() {
        let mut body = Vec::new();
        for i in 0..=MAX_MULTIPART_PARTS {
            body.extend_from_slice(format!("--B\r\nContent-Disposition: form-data; name=\"f{i}\"\r\n\r\nv\r\n").as_bytes());
        }
        body.extend_from_slice(b"--B--\r\n");
        let mut raw = IndexMap::new();
        let mut nested = HashMap::new();
        let mut files = Vec::new();
        let (mut tok, mut redir, mut hp, mut cap) = (None, None, None, None);

        let err = parse_multipart_parts(
            &body,
            "B",
            "_hp_website",
            None,
            false,
            &mut raw,
            &mut nested,
            &mut files,
            &mut tok,
            &mut redir,
            &mut hp,
            &mut cap,
        )
        .expect_err("must reject > MAX_MULTIPART_PARTS");
        assert_eq!(err.0, StatusCode::PAYLOAD_TOO_LARGE);
    }
}
