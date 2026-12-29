//! Shared argument parsing, Blueprint caching, and bounded JSON serialization for MCP prompts.

use std::collections::HashMap;
use std::sync::Arc;

use rmcp::ErrorData;
use serde_json::{Map, Value, json};
use stoke_core::schema::{EntryStatus, ResolvedField};
use stoke_core::store::ContentGraph;
use stoke_media::normalize_asset_rel_path;

use crate::prompts::MAX_WORKSPACE_DATA_BYTES;

const MAX_PROMPT_ARG_CHARS: usize = 512;
const MAX_TRANSLATE_ARRAY_ITEMS: usize = 40;

pub(super) type BlueprintFieldCache = HashMap<String, Option<Arc<Vec<ResolvedField>>>>;

pub(super) fn resolve_blueprint_fields_cached(
    graph: &ContentGraph,
    blueprint_key: &str,
    collection: &str,
    cache: &mut BlueprintFieldCache,
) -> Option<Arc<Vec<ResolvedField>>> {
    let bp = graph.resolve_collection_blueprint(blueprint_key, collection)?;
    let key = bp.key();
    if let Some(cached) = cache.get(&key) {
        return cached.clone();
    }
    let resolved = bp
        .resolve_fields(&graph.fieldsets, &graph.blocks)
        .ok()
        .map(Arc::new);
    cache.insert(key, resolved.clone());
    resolved
}

pub(super) const fn entry_status_str(status: EntryStatus) -> &'static str {
    match status {
        EntryStatus::Draft => "draft",
        EntryStatus::InReview => "in_review",
        EntryStatus::Scheduled => "scheduled",
        EntryStatus::Published => "published",
        EntryStatus::Archived => "archived",
    }
}

pub(super) fn validate_bcp47_locale(raw: &str, source_label: &str) -> Result<String, ErrorData> {
    let trimmed = raw.trim();
    let valid = !trimmed.is_empty()
        && trimmed.len() <= 32
        && trimmed.is_ascii()
        && trimmed.split('-').all(|subtag| {
            !subtag.is_empty()
                && subtag.len() <= 8
                && subtag.bytes().all(|b| b.is_ascii_alphanumeric())
        });
    if !valid {
        return Err(ErrorData::invalid_params(
            format!(
                "Invalid BCP-47 locale in {source_label}: expected 1..=32 ASCII characters matching '[A-Za-z0-9]{{1,8}}' subtags separated by '-'."
            ),
            None,
        ));
    }
    Ok(trimmed.to_owned())
}

pub(super) fn arg_optional_str(
    args: Option<&Map<String, Value>>,
    key: &str,
) -> Result<Option<String>, ErrorData> {
    let Some(val) = args.and_then(|m| m.get(key)) else {
        return Ok(None);
    };
    match val {
        Value::Null => Ok(None),
        Value::String(s) => {
            if s.contains('\0') {
                return Err(ErrorData::invalid_params(
                    format!("Prompt argument '{key}' must not contain NUL bytes."),
                    None,
                ));
            }
            let trimmed = s.trim();
            if trimmed.chars().count() > MAX_PROMPT_ARG_CHARS {
                return Err(ErrorData::invalid_params(
                    format!(
                        "Prompt argument '{key}' exceeds maximum length of {MAX_PROMPT_ARG_CHARS} characters."
                    ),
                    None,
                ));
            }
            Ok((!trimmed.is_empty()).then(|| trimmed.to_owned()))
        }
        _ => Err(ErrorData::invalid_params(
            format!("Prompt argument '{key}' must be a string."),
            None,
        )),
    }
}

pub(super) fn arg_usize(
    args: Option<&Map<String, Value>>,
    key: &str,
    default: usize,
    max: usize,
) -> Result<usize, ErrorData> {
    let Some(val) = args.and_then(|m| m.get(key)) else {
        return Ok(default);
    };
    let parsed = match val {
        Value::Null => return Ok(default),
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return Ok(default);
            }
            trimmed.parse::<usize>().map_err(|_| {
                ErrorData::invalid_params(
                    format!("Prompt argument '{key}' must be a positive integer (1..={max})."),
                    None,
                )
            })?
        }
        Value::Number(n) => {
            let raw = n.as_u64().ok_or_else(|| {
                ErrorData::invalid_params(
                    format!("Prompt argument '{key}' must be a positive integer (1..={max})."),
                    None,
                )
            })?;
            usize::try_from(raw).unwrap_or(max)
        }
        _ => {
            return Err(ErrorData::invalid_params(
                format!("Prompt argument '{key}' must be a positive integer (1..={max})."),
                None,
            ));
        }
    };
    if parsed == 0 {
        return Err(ErrorData::invalid_params(
            format!("Prompt argument '{key}' must be at least 1."),
            None,
        ));
    }
    Ok(parsed.min(max))
}

pub(super) fn arg_bool(
    args: Option<&Map<String, Value>>,
    key: &str,
    default: bool,
) -> Result<bool, ErrorData> {
    let Some(val) = args.and_then(|m| m.get(key)) else {
        return Ok(default);
    };
    match val {
        Value::Null => Ok(default),
        Value::Bool(b) => Ok(*b),
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "" => Ok(default),
            "true" => Ok(true),
            "false" => Ok(false),
            other => Err(ErrorData::invalid_params(
                format!("Prompt argument '{key}' must be 'true' or 'false' (got '{other}')."),
                None,
            )),
        },
        _ => Err(ErrorData::invalid_params(
            format!("Prompt argument '{key}' must be 'true' or 'false'."),
            None,
        )),
    }
}

pub(super) fn normalize_folder_filter(raw: &str) -> Result<String, ErrorData> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if trimmed.chars().count() > MAX_PROMPT_ARG_CHARS {
        return Err(ErrorData::invalid_params(
            format!(
                "Prompt argument 'folder' exceeds maximum length of {MAX_PROMPT_ARG_CHARS} characters."
            ),
            None,
        ));
    }
    if trimmed.starts_with('/') {
        return Err(ErrorData::invalid_params(
            "Invalid 'folder' argument: folder must be a relative path without a leading slash.",
            None,
        ));
    }
    let without_trailing = trimmed.trim_end_matches('/');
    if without_trailing.is_empty() || without_trailing == "." {
        return Err(ErrorData::invalid_params(
            "Invalid 'folder' argument: folder must be a clean relative path.",
            None,
        ));
    }
    normalize_asset_rel_path(without_trailing).map_err(|err| {
        tracing::warn!(
            target: "stoke::mcp::prompts",
            folder = %trimmed,
            error = %err,
            "rejected unsafe folder argument in prompt"
        );
        ErrorData::invalid_params(
            "Invalid 'folder' argument: must be a clean relative asset folder path.",
            None,
        )
    })
}

/// Exact encoded byte length of a single character after JSON serialization plus `<`/`>` Unicode escaping.
const fn encoded_json_char_bytes(ch: char) -> usize {
    match ch {
        '<' | '>' => 6,
        '"' | '\\' | '\x08' | '\x0c' | '\n' | '\r' | '\t' => 2,
        c if (c as u32) < 0x20 => 6,
        c => c.len_utf8(),
    }
}

pub(super) fn encoded_str_bytes(input: &str) -> usize {
    input.chars().map(encoded_json_char_bytes).sum()
}

/// Truncates `input` on valid UTF-8 `char` boundaries so its JSON + `<`/`>`-escaped byte length
/// never exceeds `max_bytes`.
pub(super) fn truncate_encoded_bytes(input: &str, max_bytes: usize) -> (String, bool) {
    if encoded_str_bytes(input) <= max_bytes {
        return (input.to_owned(), false);
    }
    let ellipsis_bytes = '…'.len_utf8(); // 3 bytes
    if max_bytes < ellipsis_bytes {
        return (String::new(), !input.is_empty());
    }
    let content_limit = max_bytes - ellipsis_bytes;
    let mut used = 0usize;
    let mut out = String::new();
    for ch in input.chars() {
        let ch_bytes = encoded_json_char_bytes(ch);
        if used + ch_bytes > content_limit {
            break;
        }
        out.push(ch);
        used += ch_bytes;
    }
    out.push('…');
    (out, true)
}

pub(super) fn bound_json_value(
    value: Value,
    max_string_bytes: usize,
    budget_bytes: &mut usize,
) -> (Value, bool) {
    match value {
        Value::String(s) => {
            if s.is_empty() {
                return (Value::String(String::new()), false);
            }
            let cap = max_string_bytes.min(*budget_bytes);
            if cap == 0 {
                return (Value::String("…".to_owned()), true);
            }
            let (bounded, trunc) = truncate_encoded_bytes(&s, cap);
            let consumed = encoded_str_bytes(&bounded);
            *budget_bytes = budget_bytes.saturating_sub(consumed);
            (Value::String(bounded), trunc)
        }
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len().min(MAX_TRANSLATE_ARRAY_ITEMS));
            let mut truncated = items.len() > MAX_TRANSLATE_ARRAY_ITEMS;
            for item in items.into_iter().take(MAX_TRANSLATE_ARRAY_ITEMS) {
                *budget_bytes = budget_bytes.saturating_sub(2);
                let (bounded, item_trunc) =
                    bound_json_value(item, max_string_bytes, budget_bytes);
                if item_trunc {
                    truncated = true;
                }
                out.push(bounded);
            }
            (Value::Array(out), truncated)
        }
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            let mut truncated = false;
            for (k, v) in map {
                *budget_bytes =
                    budget_bytes.saturating_sub(encoded_str_bytes(&k).saturating_add(6));
                let (bounded, v_trunc) = bound_json_value(v, max_string_bytes, budget_bytes);
                if v_trunc {
                    truncated = true;
                }
                out.insert(k, bounded);
            }
            (Value::Object(out), truncated)
        }
        other => (other, false),
    }
}

/// Serializes JSON safely for embedding inside `<workspace_data>...</workspace_data>`,
/// escaping `<` and `>` as Unicode escapes (`\u003c`, `\u003e`) so untrusted CMS data
/// can never close the `<workspace_data>` delimiter tag while remaining valid JSON.
pub(super) fn encode_safe_workspace_json(value: &Value) -> Result<String, ErrorData> {
    let raw = serde_json::to_string(value).map_err(|err| {
        ErrorData::internal_error(format!("Prompt JSON serialization failed: {err}"), None)
    })?;
    Ok(raw.replace('<', "\\u003c").replace('>', "\\u003e"))
}

/// Packs `items` into `envelope[items_key]` while guaranteeing the encoded JSON strictly fits
/// within [`MAX_WORKSPACE_DATA_BYTES`] (48 KiB).
pub(super) fn pack_bounded_items_json(
    mut envelope: Map<String, Value>,
    items_key: &str,
    items: Vec<Value>,
    already_truncated: bool,
) -> Result<String, ErrorData> {
    let mut accepted: Vec<Value> = Vec::new();
    let mut truncated = already_truncated;

    envelope.insert(items_key.to_owned(), Value::Array(Vec::new()));
    envelope.insert("returned".to_owned(), json!(0));
    envelope.insert("truncated".to_owned(), json!(true));
    let base_overhead = encode_safe_workspace_json(&Value::Object(envelope.clone()))?.len() + 16;
    let mut used_bytes = base_overhead;

    for item in items {
        let item_len = encode_safe_workspace_json(&item)?.len() + 1;
        if used_bytes + item_len <= MAX_WORKSPACE_DATA_BYTES {
            used_bytes += item_len;
            accepted.push(item);
        } else {
            truncated = true;
            break;
        }
    }

    loop {
        envelope.insert("returned".to_owned(), json!(accepted.len()));
        envelope.insert("truncated".to_owned(), json!(truncated));
        envelope.insert(items_key.to_owned(), Value::Array(accepted.clone()));
        let encoded = encode_safe_workspace_json(&Value::Object(envelope.clone()))?;
        if encoded.len() <= MAX_WORKSPACE_DATA_BYTES || accepted.is_empty() {
            return Ok(encoded);
        }
        accepted.pop();
        truncated = true;
    }
}
