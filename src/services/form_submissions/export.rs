//! Formula-safe CSV & JSON submission exports using unclipped chunked SQL queries (no 200-row
//! truncation!) and recursive Blueprint-aware PII redaction.

use std::collections::{HashMap, HashSet};

use chrono::Utc;
use serde_json::{Value as JsonValue, json};
use stoke_core::models::FormConfig;
use stoke_core::schema::{Blueprint, FieldDefinition, ValidationRule};
use stoke_core::store::ContentGraph;

use crate::models::FormSubmissionFile;
use crate::services::form_submissions::repository::fetch_export_chunk;
use crate::services::form_submissions::{
    FormSubmissionError, FormSubmissionService, SubmissionListItem, SubmissionQueryParams,
    escape_csv_cell, redact_origin_uri, redact_pii_string, to_list_item,
};

/// Chunk size fetched per SQL page during CSV/JSON exports (unbounded total rows, bounded RAM per chunk).
const EXPORT_CHUNK_SIZE: u64 = 500;

struct PiiFieldHints {
    email_fields: HashSet<String>,
    phone_fields: HashSet<String>,
}

impl PiiFieldHints {
    fn from_blueprint(blueprint: Option<&Blueprint>, graph: Option<&ContentGraph>) -> Self {
        let mut hints = Self {
            email_fields: HashSet::new(),
            phone_fields: HashSet::new(),
        };
        let (Some(bp), Some(g)) = (blueprint, graph) else {
            return hints;
        };
        let Ok(resolved) = bp.resolve_fields(&g.fieldsets, &g.blocks) else {
            return hints;
        };
        for rf in resolved {
            hints.inspect_field(&rf.field);
        }
        hints
    }

    fn inspect_field(&mut self, field: &FieldDefinition) {
        let input_type = field
            .config
            .get("input_type")
            .and_then(JsonValue::as_str)
            .unwrap_or("");
        if input_type == "email"
            || field
                .validate
                .iter()
                .any(|r| matches!(r, ValidationRule::Email))
        {
            self.email_fields.insert(field.handle.clone());
        }
        if input_type == "tel"
            || field
                .validate
                .iter()
                .any(|r| matches!(r, ValidationRule::Phone))
        {
            self.phone_fields.insert(field.handle.clone());
        }
    }

    fn is_email_key(&self, key: &str) -> bool {
        self.email_fields.contains(key) || key.to_ascii_lowercase().contains("email")
    }

    fn is_phone_key(&self, key: &str) -> bool {
        let lower = key.to_ascii_lowercase();
        self.phone_fields.contains(key)
            || lower.contains("phone")
            || lower.contains("tel")
            || lower.contains("mobile")
            || lower.contains("cell")
            || lower.contains("whatsapp")
    }
}

fn redact_json_value(
    val: &mut JsonValue,
    key_hint: Option<&str>,
    hints: &PiiFieldHints,
) {
    match val {
        JsonValue::String(s) => {
            let is_email = key_hint.is_some_and(|k| hints.is_email_key(k));
            let is_phone = key_hint.is_some_and(|k| hints.is_phone_key(k));
            *s = redact_pii_string(s, is_email, is_phone);
        }
        JsonValue::Array(items) => {
            for item in items.iter_mut() {
                redact_json_value(item, key_hint, hints);
            }
        }
        JsonValue::Object(map) => {
            for (k, v) in map.iter_mut() {
                redact_json_value(v, Some(k), hints);
            }
        }
        _ => {}
    }
}

/// Hard upper bound on rows buffered in memory during a single HTTP/CLI export to prevent
/// unbounded RAM exhaustion on high-volume forms.
const MAX_EXPORT_ROWS: usize = 50_000;

/// Fetches matching submissions across SQL chunks (up to [`MAX_EXPORT_ROWS`]) along with
/// file metadata for the matched submissions.
async fn fetch_all_matching_for_export(
    params: &SubmissionQueryParams,
) -> Result<(Vec<SubmissionListItem>, HashMap<i64, Vec<FormSubmissionFile>>), FormSubmissionError> {
    let mut items: Vec<SubmissionListItem> = Vec::new();
    let mut files_by_sub: HashMap<i64, Vec<FormSubmissionFile>> = HashMap::new();
    let mut last_id: Option<i64> = None;

    loop {
        let batch = fetch_export_chunk(params, last_id, EXPORT_CHUNK_SIZE).await?;

        if batch.is_empty() {
            break;
        }
        if items.len().saturating_add(batch.len()) > MAX_EXPORT_ROWS {
            return Err(FormSubmissionError::ExportLimitExceeded {
                max_rows: MAX_EXPORT_ROWS,
            });
        }
        let batch_len = batch.len();
        last_id = batch.last().map(|r| r.id);

        let batch_ids: Vec<i64> = batch.iter().map(|r| r.id).collect();
        let batch_files = FormSubmissionFile::query()
            .filter(FormSubmissionFile::submission_id.is_in(batch_ids))
            .get()
            .await
            .map_err(|e| FormSubmissionError::Database(e.to_string()))?;
        for f in batch_files {
            if let Some(sid) = f.submission_id {
                files_by_sub.entry(sid).or_default().push(f);
            }
        }

        for row in &batch {
            let fcount = files_by_sub.get(&row.id).map_or(0, Vec::len);
            items.push(to_list_item(row, fcount));
        }

        if (batch_len as u64) < EXPORT_CHUNK_SIZE {
            break;
        }
    }

    Ok((items, files_by_sub))
}

impl FormSubmissionService {
    /// Exports filtered submissions as a formula-injection-safe UTF-8 CSV string.
    pub async fn export_csv(
        form: &FormConfig,
        blueprint: Option<&Blueprint>,
        graph: &ContentGraph,
        params: SubmissionQueryParams,
    ) -> Result<String, FormSubmissionError> {
        Self::export_csv_with_options(form, blueprint, graph, params, false).await
    }

    /// Exports ALL matching filtered submissions as a formula-injection-safe UTF-8 CSV string
    /// with optional recursive PII redaction.
    pub async fn export_csv_with_options(
        form: &FormConfig,
        blueprint: Option<&Blueprint>,
        graph: &ContentGraph,
        mut params: SubmissionQueryParams,
        redact_pii: bool,
    ) -> Result<String, FormSubmissionError> {
        params.form_handle = form.handle.clone();
        let (items, files_by_sub) = fetch_all_matching_for_export(&params).await?;
        let hints = PiiFieldHints::from_blueprint(blueprint, Some(graph));

        let field_handles: Vec<String> = blueprint
            .and_then(|bp| bp.resolve_fields(&graph.fieldsets, &graph.blocks).ok())
            .map(|rfs| rfs.into_iter().map(|rf| rf.field.handle).collect())
            .unwrap_or_default();

        let mut headers = vec![
            "submission_id".to_owned(),
            "status".to_owned(),
            "created_at".to_owned(),
            "site".to_owned(),
            "entry_id".to_owned(),
            "origin_uri".to_owned(),
        ];
        headers.extend(field_handles.iter().cloned());

        let mut out = String::new();
        out.push_str(
            &headers
                .iter()
                .map(|h| escape_csv_cell(h))
                .collect::<Vec<_>>()
                .join(","),
        );
        out.push('\n');

        for item in &items {
            let mut cols = Vec::with_capacity(headers.len());
            cols.push(escape_csv_cell(&item.submission_id));
            cols.push(escape_csv_cell(&item.status));
            cols.push(escape_csv_cell(&item.created_at.to_rfc3339()));
            cols.push(escape_csv_cell(&item.site));
            cols.push(escape_csv_cell(item.entry_id.as_deref().unwrap_or("")));
            let origin = item.origin_uri.as_deref().unwrap_or("");
            let origin_cell = if redact_pii {
                redact_origin_uri(origin)
            } else {
                origin.to_owned()
            };
            cols.push(escape_csv_cell(&origin_cell));

            let sub_files = files_by_sub.get(&item.db_id);
            for handle in &field_handles {
                let is_email = hints.is_email_key(handle);
                let is_phone = hints.is_phone_key(handle);
                let mut cell = match item.data.get(handle) {
                    Some(JsonValue::String(s)) => {
                        if let Some(matched) =
                            sub_files.and_then(|list| list.iter().find(|f| f.file_id == *s))
                        {
                            format!("{} ({})", matched.original_name, matched.file_id)
                        } else {
                            s.clone()
                        }
                    }
                    Some(JsonValue::Bool(b)) => b.to_string(),
                    Some(JsonValue::Number(n)) => n.to_string(),
                    Some(JsonValue::Array(arr)) => arr
                        .iter()
                        .map(|v| match v {
                            JsonValue::String(s) => {
                                if let Some(matched) =
                                    sub_files.and_then(|list| list.iter().find(|f| f.file_id == *s))
                                {
                                    format!("{} ({})", matched.original_name, matched.file_id)
                                } else {
                                    s.clone()
                                }
                            }
                            other => other.to_string(),
                        })
                        .collect::<Vec<_>>()
                        .join("; "),
                    Some(JsonValue::Object(obj)) => {
                        let mut cloned = JsonValue::Object(obj.clone());
                        if redact_pii {
                            redact_json_value(&mut cloned, Some(handle), &hints);
                        }
                        serde_json::to_string(&cloned).unwrap_or_default()
                    }
                    Some(JsonValue::Null) | None => String::new(),
                };
                if redact_pii && !matches!(item.data.get(handle), Some(JsonValue::Object(_))) {
                    cell = redact_pii_string(&cell, is_email, is_phone);
                }
                cols.push(escape_csv_cell(&cell));
            }
            out.push_str(&cols.join(","));
            out.push('\n');
        }

        Ok(out)
    }

    /// Exports ALL matching filtered submissions as pretty JSON (with optional recursive PII masking).
    pub async fn export_json(
        form: &FormConfig,
        params: SubmissionQueryParams,
        redact_pii: bool,
    ) -> Result<String, FormSubmissionError> {
        Self::export_json_with_blueprint(form, None, None, params, redact_pii).await
    }

    /// Exports ALL matching filtered submissions as pretty JSON using optional Blueprint hints for
    /// recursive PII redaction.
    pub async fn export_json_with_blueprint(
        form: &FormConfig,
        blueprint: Option<&Blueprint>,
        graph: Option<&ContentGraph>,
        mut params: SubmissionQueryParams,
        redact_pii: bool,
    ) -> Result<String, FormSubmissionError> {
        params.form_handle = form.handle.clone();
        let (mut items, _) = fetch_all_matching_for_export(&params).await?;
        let hints = PiiFieldHints::from_blueprint(blueprint, graph);

        if redact_pii {
            for item in &mut items {
                item.ip_hash_or_addr = item
                    .ip_hash_or_addr
                    .as_ref()
                    .map(|_| "[redacted]".to_owned());
                if let Some(ref origin) = item.origin_uri {
                    item.origin_uri = Some(redact_origin_uri(origin));
                }
                for reason in &mut item.spam_reasons {
                    reason.redact_pii();
                }
                for (k, v) in item.data.iter_mut() {
                    redact_json_value(v, Some(k), &hints);
                }
            }
        }

        let total = items.len() as u64;
        serde_json::to_string_pretty(&json!({
            "form": form.handle,
            "exported_at": Utc::now().to_rfc3339(),
            "total": total,
            "submissions": items,
        }))
        .map_err(|e| FormSubmissionError::Database(e.to_string()))
    }
}
