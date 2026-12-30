//! PII-safe aggregate form analytics (`summarize_form_submissions`).
//!
//! Strictly allowlists `option_distributions` keys against declared Blueprint `options` / booleans
//! / bounded rating numbers so attacker-supplied prompt-injection strings (e.g. from rescued spam
//! or unoptioned selects) can never leak unwrapped as JSON keys.

use std::collections::{BTreeMap, HashSet};

use futures_util::TryStreamExt as _;
use serde_json::Value as JsonValue;
use stoke_core::schema::{FieldDefinition, FieldType, ResolvedField, ValidationRule};

use crate::compat::workflow::jiff_to_chrono;
use crate::models::FormSubmission;
use crate::services::form_submissions::{
    FormSubmissionError, FormSubmissionService, FormSubmissionsSummary,
};

fn declared_allowed_options(field: &FieldDefinition) -> Option<HashSet<String>> {
    let mut set = HashSet::new();
    if let Some(opts) = field.config.get("options") {
        if let Some(arr) = opts.as_array() {
            for item in arr {
                if let Some(s) = item.as_str() {
                    set.insert(s.to_owned());
                } else if let Some(s) = item.get("value").and_then(JsonValue::as_str) {
                    set.insert(s.to_owned());
                }
            }
        } else if let Some(obj) = opts.as_object() {
            for k in obj.keys() {
                set.insert(k.clone());
            }
        }
    }
    for rule in &field.validate {
        if let ValidationRule::AllowedValues { values } = rule {
            for v in values {
                set.insert(v.clone());
            }
        }
    }
    (!set.is_empty()).then_some(set)
}

impl FormSubmissionService {
    /// Builds a PII-safe aggregate summary for `form_handle` via chunked keyset scanning.
    pub async fn summarize_form(
        form_handle: &str,
        resolved_fields: &[ResolvedField],
    ) -> Result<FormSubmissionsSummary, FormSubmissionError> {
        let mut total_non_spam = 0u64;
        let mut by_status: BTreeMap<String, u64> = BTreeMap::new();
        let mut by_day: BTreeMap<String, u64> = BTreeMap::new();
        let mut by_entry: BTreeMap<String, u64> = BTreeMap::new();
        let mut option_distributions: BTreeMap<String, BTreeMap<String, u64>> = BTreeMap::new();

        let aggregatable: Vec<(&ResolvedField, Option<HashSet<String>>)> = resolved_fields
            .iter()
            .filter_map(|rf| match rf.field.field_type {
                FieldType::Select | FieldType::Checkboxes => {
                    // Only aggregate choice fields that declare explicit options (or bucket unknown as "_other").
                    let allowed = declared_allowed_options(&rf.field)?;
                    Some((rf, Some(allowed)))
                }
                FieldType::Toggle => Some((rf, None)),
                FieldType::Number
                    if matches!(
                        rf.field.config.get("display").and_then(JsonValue::as_str),
                        Some("rating" | "scale")
                    ) =>
                {
                    Some((rf, None))
                }
                _ => None,
            })
            .collect();

        let mut stream = FormSubmission::query()
            .filter(FormSubmission::form_handle.eq(form_handle))
            .chunk_by_id(500);

        while let Some(batch) = stream
            .try_next()
            .await
            .map_err(|e| FormSubmissionError::Database(e.to_string()))?
        {
            for row in batch {
                *by_status.entry(row.status.clone()).or_default() += 1;
                if row.status == "spam" {
                    continue;
                }
                total_non_spam += 1;
                if let Ok(dt) = jiff_to_chrono(row.created_at) {
                    *by_day.entry(dt.format("%Y-%m-%d").to_string()).or_default() += 1;
                }
                if let Some(eid) = row.entry_id.as_deref().filter(|s| !s.is_empty()) {
                    *by_entry.entry(eid.to_owned()).or_default() += 1;
                }
                if let Ok(JsonValue::Object(map)) =
                    serde_json::from_str::<JsonValue>(&row.data_json)
                {
                    for (rf, allowed_opt) in &aggregatable {
                        let Some(val) = map.get(&rf.field.handle) else {
                            continue;
                        };
                        let bucket = option_distributions
                            .entry(rf.field.handle.clone())
                            .or_default();
                        match (rf.field.field_type, val) {
                            (FieldType::Toggle, JsonValue::Bool(b)) => {
                                *bucket.entry(b.to_string()).or_default() += 1;
                            }
                            (FieldType::Number, JsonValue::Number(n)) => {
                                *bucket.entry(n.to_string()).or_default() += 1;
                            }
                            (FieldType::Select | FieldType::Checkboxes, JsonValue::String(s))
                                if !s.is_empty() =>
                            {
                                let key = match allowed_opt {
                                    Some(set) if set.contains(s) => s.clone(),
                                    _ => "_other".to_owned(),
                                };
                                *bucket.entry(key).or_default() += 1;
                            }
                            (FieldType::Select | FieldType::Checkboxes, JsonValue::Array(items)) => {
                                for item in items {
                                    if let Some(s) = item.as_str()
                                        && !s.is_empty()
                                    {
                                        let key = match allowed_opt {
                                            Some(set) if set.contains(s) => s.to_owned(),
                                            _ => "_other".to_owned(),
                                        };
                                        *bucket.entry(key).or_default() += 1;
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
        }

        Ok(FormSubmissionsSummary {
            form_handle: form_handle.to_owned(),
            total_non_spam,
            by_status,
            by_day,
            by_entry,
            option_distributions,
        })
    }
}
