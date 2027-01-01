//! Runtime Blueprint validator with conditional visibility, structural checks, and
//! cross-graph referential hooks.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex};

use chrono::{DateTime, NaiveDate, SecondsFormat};
use indexmap::IndexMap;
use regex::{Regex, RegexBuilder};
use serde_json::Value;

use crate::schema::blueprint::{
    Blueprint, BlueprintError, BlueprintFieldEntry, FieldDefinition, FieldType, MAX_IMPORT_DEPTH,
    MAX_NESTING_DEPTH, ResolvedField, ValidationRule, is_valid_phone_number,
    is_valid_wall_clock_time,
};
use crate::schema::condition::ConditionContext;
use crate::schema::field_value::{AesopNode, FieldValue, RESERVED_REPLICATOR_KEYS};
use crate::schema::fieldset::Fieldset;
use crate::validation::diagnostic::{
    ValidationDiagnostic, accepted_error, allowed_mime_types_error, color_format_error,
    date_format_error, email_error, enum_error, hidden_field_has_value_warning, join_field_path,
    join_index_path, max_items_error, max_length_error, max_value_error, min_items_error,
    min_length_error, min_value_error, multiple_of_error, phone_error, reference_not_found_error,
    regex_error, required_error, reserved_key_error, schema_error, slug_format_error,
    summarize_field_value, time_format_error, time_range_error, type_error,
    unique_in_collection_error, unique_items_error, unknown_block_type_error, unknown_field_error,
    url_error,
};

static SLUG_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9]+(?:-[a-z0-9]+)*$").expect("valid slug regex"));

static COLOR_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^#([0-9a-fA-F]{3}|[0-9a-fA-F]{6}|[0-9a-fA-F]{8})$").expect("valid color regex")
});

/// Bounded cache of compiled user Blueprint regex patterns (prevents repeated NFA compilation
/// on public form submission / Precognition traffic while bounding memory to 512 entries).
static COMPILED_REGEX_CACHE: LazyLock<Mutex<HashMap<String, Regex>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn compile_cached_regex(pattern: &str) -> Result<Regex, regex::Error> {
    if let Ok(guard) = COMPILED_REGEX_CACHE.lock()
        && let Some(re) = guard.get(pattern)
    {
        return Ok(re.clone());
    }
    let compiled = RegexBuilder::new(pattern)
        .size_limit(1 << 20)
        .dfa_size_limit(1 << 20)
        .build()?;
    if let Ok(mut guard) = COMPILED_REGEX_CACHE.lock() {
        if guard.len() >= 512 {
            guard.clear();
        }
        guard.insert(pattern.to_owned(), compiled.clone());
    }
    Ok(compiled)
}

/// Asset metadata returned by [`ReferentialLookup::asset_info`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetInfo {
    /// Canonical disk-relative asset path.
    pub path: String,
    /// Detected or sidecar-recorded MIME type, if available.
    pub mime_type: Option<String>,
}

/// Read-only lookup hooks for cross-graph referential and uniqueness checks.
///
/// Allows `T1.3` validation to run standalone against in-memory test doubles and
/// plug directly into `ContentGraph` in `T1.7` without circular dependencies.
pub trait ReferentialLookup: Send + Sync {
    /// Returns `true` if an entry identified by `id_or_slug` exists in `site`
    /// (restricted to `allowed_collections` when non-empty).
    fn entry_exists(&self, id_or_slug: &str, allowed_collections: &[String], site: &str) -> bool;

    /// Returns `true` if a taxonomy term identified by `slug_or_id` exists in `site`
    /// (restricted to `allowed_taxonomies` when non-empty).
    fn term_exists(&self, slug_or_id: &str, allowed_taxonomies: &[String], site: &str) -> bool;

    /// Looks up an asset on `disk` at `path`.
    fn asset_info(&self, disk: &str, path: &str) -> Option<AssetInfo>;

    /// Returns `Some(conflicting_entry_id)` if another entry in `(collection, site)`
    /// (excluding `exclude_entry_id`) already holds `value` at `field_handle`.
    fn find_unique_conflict(
        &self,
        collection: &str,
        site: &str,
        field_handle: &str,
        value: &FieldValue,
        exclude_entry_id: Option<&str>,
    ) -> Option<String>;
}

/// Contextual dependencies and options passed to [`validate_data`] and [`validate_value`].
pub struct ValidationContext<'a> {
    /// Registered reusable fieldsets keyed by handle.
    pub fieldsets: &'a HashMap<String, Arc<Fieldset>>,
    /// Registered global block schemas keyed by handle.
    pub blocks: &'a HashMap<String, Arc<Blueprint>>,
    /// Workspace-relative POSIX path of the file being validated.
    pub file: String,
    /// Active site handle (e.g., `"default"`, `"en"`).
    pub site: String,
    /// Owning collection handle (when validating a collection entry).
    pub collection: Option<String>,
    /// Current entry ID excluded from [`ValidationRule::UniqueInCollection`] checks.
    pub entry_id: Option<String>,
    /// Optional cross-graph lookup provider for `entries`, `terms`, `asset`, and uniqueness checks.
    pub referential: Option<&'a dyn ReferentialLookup>,
    /// When `true` (CI/project lint), emits `Warning` `hidden_field_has_value` for non-null hidden fields.
    pub strict: bool,
    /// When `false` (default), undeclared keys in root/group/block objects emit `unknown_field` errors.
    pub allow_unknown_fields: bool,
    /// Optional pre-resolved blueprint & block field cache from [`crate::store::ContentGraph`].
    pub resolved_blueprints: Option<&'a HashMap<String, Arc<Vec<ResolvedField>>>>,
}

impl<'a> ValidationContext<'a> {
    /// Creates a [`ValidationContext`] with default file (`"<inline>"`), site (`"default"`),
    /// `strict: false`, and `allow_unknown_fields: false`.
    #[must_use]
    pub fn new(
        fieldsets: &'a HashMap<String, Arc<Fieldset>>,
        blocks: &'a HashMap<String, Arc<Blueprint>>,
    ) -> Self {
        Self {
            fieldsets,
            blocks,
            file: "<inline>".to_owned(),
            site: "default".to_owned(),
            collection: None,
            entry_id: None,
            referential: None,
            strict: false,
            allow_unknown_fields: false,
            resolved_blueprints: None,
        }
    }

    /// Supplies a pre-resolved blueprint/block cache to avoid re-resolving block schemas per item.
    #[must_use]
    pub const fn with_resolved_blueprints(
        mut self,
        resolved_blueprints: &'a HashMap<String, Arc<Vec<ResolvedField>>>,
    ) -> Self {
        self.resolved_blueprints = Some(resolved_blueprints);
        self
    }

    /// Sets the workspace-relative POSIX file path recorded on diagnostics.
    #[must_use]
    pub fn with_file(mut self, file: impl Into<String>) -> Self {
        self.file = file.into();
        self
    }

    /// Sets the site handle used by referential and uniqueness checks.
    #[must_use]
    pub fn with_site(mut self, site: impl Into<String>) -> Self {
        self.site = site.into();
        self
    }

    /// Sets the owning collection handle for `UniqueInCollection` checks.
    #[must_use]
    pub fn with_collection(mut self, collection: impl Into<String>) -> Self {
        self.collection = Some(collection.into());
        self
    }

    /// Sets the current entry ID excluded from `UniqueInCollection` checks.
    #[must_use]
    pub fn with_entry_id(mut self, entry_id: impl Into<String>) -> Self {
        self.entry_id = Some(entry_id.into());
        self
    }

    /// Attaches a [`ReferentialLookup`] implementation.
    #[must_use]
    pub fn with_referential(mut self, referential: &'a dyn ReferentialLookup) -> Self {
        self.referential = Some(referential);
        self
    }

    /// Enables or disables strict mode (warnings for non-null hidden conditional fields).
    #[must_use]
    pub const fn with_strict(mut self, strict: bool) -> Self {
        self.strict = strict;
        self
    }

    /// Controls whether undeclared keys in objects trigger `unknown_field` diagnostics.
    #[must_use]
    pub const fn with_allow_unknown_fields(mut self, allow: bool) -> Self {
        self.allow_unknown_fields = allow;
        self
    }
}

/// Validates an entire Blueprint data map (`entry.data`, `global.data`, or `term.data`).
///
/// 1. Resolves `blueprint.resolve_fields(ctx.fieldsets, ctx.blocks)`. If schema resolution fails,
///    emits a `DiagnosticCategory::Schema` error at `field_path: None` and returns immediately.
/// 2. Evaluates each resolved field in deterministic declaration order using
///    `ConditionContext { root: data, local: data }`.
/// 3. Flags undeclared keys in `data` with `rule: "unknown_field"` when `!ctx.allow_unknown_fields`.
#[must_use]
pub fn validate_data(
    blueprint: &Blueprint,
    data: &IndexMap<String, FieldValue>,
    ctx: &ValidationContext<'_>,
) -> Vec<ValidationDiagnostic> {
    let resolved = match blueprint.resolve_fields(ctx.fieldsets, ctx.blocks) {
        Ok(fields) => fields,
        Err(err) => {
            return vec![schema_error(
                &ctx.file,
                None,
                &err.to_string(),
                format!("Blueprint '{}' schema resolution failed: {err}", blueprint.key()),
                "Fix the blueprint, fieldset, or block schema definition and retry.".to_owned(),
            )];
        }
    };

    let cond_ctx = ConditionContext {
        root: data,
        local: data,
    };

    let mut diagnostics = Vec::new();
    let mut declared_handles = HashSet::with_capacity(resolved.len());

    for rf in &resolved {
        declared_handles.insert(rf.field.handle.as_str());
        let field_path = join_field_path("data", &rf.field.handle);
        let value = data.get(&rf.field.handle);
        validate_value_at_depth(
            &rf.field,
            value,
            &cond_ctx,
            &field_path,
            ctx,
            0,
            &mut diagnostics,
        );
    }

    if !ctx.allow_unknown_fields {
        let scope = blueprint.key();
        for (key, val) in data {
            if !declared_handles.contains(key.as_str()) {
                let key_path = join_field_path("data", key);
                diagnostics.push(unknown_field_error(
                    &ctx.file,
                    &key_path,
                    key,
                    &scope,
                    summarize_field_value(val),
                ));
            }
        }
    }

    diagnostics
}

/// Validates a single field value against `field` in the given `cond_ctx`, `field_path`, and `ctx`.
///
/// Handles visibility (`show_when`/`hide_when`) bypass, requiredness, type compatibility for all
/// 20 `FieldType`s, all `ValidationRule`s, nested `Group`/`Replicator`/`Aesop`/`Link` structures,
/// and `ReferentialLookup` checks.
#[must_use]
pub fn validate_value(
    field: &FieldDefinition,
    value: Option<&FieldValue>,
    cond_ctx: &ConditionContext<'_>,
    field_path: &str,
    ctx: &ValidationContext<'_>,
) -> Vec<ValidationDiagnostic> {
    let mut diagnostics = Vec::new();
    validate_value_at_depth(field, value, cond_ctx, field_path, ctx, 0, &mut diagnostics);
    diagnostics
}

fn validate_value_at_depth(
    field: &FieldDefinition,
    value: Option<&FieldValue>,
    cond_ctx: &ConditionContext<'_>,
    field_path: &str,
    ctx: &ValidationContext<'_>,
    depth: usize,
    diagnostics: &mut Vec<ValidationDiagnostic>,
) {
    // 1. Conditional visibility bypass (R1.1 §1.2).
    if !field.is_visible_in(cond_ctx) {
        if ctx.strict
            && let Some(val) = value
            && !matches!(val, FieldValue::Null)
        {
            diagnostics.push(hidden_field_has_value_warning(
                &ctx.file,
                field_path,
                summarize_field_value(val),
            ));
        }
        return;
    }

    // 2. Requiredness & missing/null check.
    let is_required = field.required
        || field
            .validate
            .iter()
            .any(|r| matches!(r, ValidationRule::Required));
    let has_accepted = field
        .validate
        .iter()
        .any(|r| matches!(r, ValidationRule::Accepted));

    let Some(val) = value else {
        if has_accepted {
            diagnostics.push(accepted_error(&ctx.file, field_path, "null".to_owned()));
        } else if is_required {
            diagnostics.push(required_error(
                &ctx.file,
                field_path,
                &field.handle,
                field.field_type.as_str(),
                "null",
            ));
        }
        return;
    };

    if matches!(val, FieldValue::Null) {
        if has_accepted {
            diagnostics.push(accepted_error(&ctx.file, field_path, "null".to_owned()));
        } else if is_required {
            diagnostics.push(required_error(
                &ctx.file,
                field_path,
                &field.handle,
                field.field_type.as_str(),
                "null",
            ));
        }
        return;
    }

    // 3. Required empty-value check on matching scalar/container types.
    if has_accepted && !matches!(val, FieldValue::Bool(true)) {
        diagnostics.push(accepted_error(
            &ctx.file,
            field_path,
            summarize_field_value(val),
        ));
        return;
    }

    if is_required && is_required_value_empty(field, val) {
        diagnostics.push(required_error(
            &ctx.file,
            field_path,
            &field.handle,
            field.field_type.as_str(),
            &summarize_field_value(val),
        ));
        return;
    }

    // 4. FieldType + rule validation.
    match field.field_type {
        FieldType::Text | FieldType::Textarea | FieldType::Markdown | FieldType::Code => {
            let FieldValue::String(s) = val else {
                diagnostics.push(type_error(
                    &ctx.file,
                    field_path,
                    "string",
                    val.type_name(),
                    summarize_field_value(val),
                ));
                return;
            };
            validate_string_rules(s, field, field_path, true, ctx, diagnostics);
            check_unique_in_collection(field, val, field_path, ctx, diagnostics);
        }

        FieldType::Slug => {
            let FieldValue::String(s) = val else {
                diagnostics.push(type_error(
                    &ctx.file,
                    field_path,
                    "string",
                    val.type_name(),
                    summarize_field_value(val),
                ));
                return;
            };
            if !SLUG_REGEX.is_match(s) {
                diagnostics.push(slug_format_error(&ctx.file, field_path, s));
            }
            validate_string_rules(s, field, field_path, true, ctx, diagnostics);
            check_unique_in_collection(field, val, field_path, ctx, diagnostics);
        }

        FieldType::Color => {
            let FieldValue::String(s) = val else {
                diagnostics.push(type_error(
                    &ctx.file,
                    field_path,
                    "string",
                    val.type_name(),
                    summarize_field_value(val),
                ));
                return;
            };
            if !COLOR_REGEX.is_match(s) {
                diagnostics.push(color_format_error(&ctx.file, field_path, s));
            }
            validate_string_rules(s, field, field_path, true, ctx, diagnostics);
            check_unique_in_collection(field, val, field_path, ctx, diagnostics);
        }

        FieldType::Toggle => {
            let FieldValue::Bool(flag) = val else {
                diagnostics.push(type_error(
                    &ctx.file,
                    field_path,
                    "boolean",
                    val.type_name(),
                    summarize_field_value(val),
                ));
                return;
            };
            if has_accepted && !*flag {
                diagnostics.push(accepted_error(
                    &ctx.file,
                    field_path,
                    summarize_field_value(val),
                ));
            }
            check_unique_in_collection(field, val, field_path, ctx, diagnostics);
        }

        FieldType::Number => {
            validate_number_field(field, val, field_path, ctx, diagnostics);
        }

        FieldType::Date => {
            validate_date_field(field, val, field_path, ctx, diagnostics);
        }

        FieldType::Time => {
            validate_time_field(field, val, field_path, ctx, diagnostics);
        }

        FieldType::Select | FieldType::Checkboxes => {
            validate_enum_field(field, val, field_path, ctx, diagnostics);
        }

        FieldType::Asset | FieldType::Entries | FieldType::Terms => {
            validate_reference_field(field, val, field_path, ctx, diagnostics);
        }

        FieldType::File => {
            validate_file_field(field, val, field_path, ctx, diagnostics);
        }

        FieldType::Link => {
            validate_link_field(field, val, field_path, ctx, diagnostics);
            check_unique_in_collection(field, val, field_path, ctx, diagnostics);
        }

        FieldType::Group => {
            validate_group_field(field, val, cond_ctx, field_path, ctx, depth, diagnostics);
        }

        FieldType::Replicator => {
            validate_replicator_field(field, val, cond_ctx, field_path, ctx, depth, diagnostics);
        }

        FieldType::Aesop => {
            validate_aesop_field(field, val, cond_ctx, field_path, ctx, depth, diagnostics);
        }
    }
}

fn is_required_value_empty(field: &FieldDefinition, val: &FieldValue) -> bool {
    match field.field_type {
        FieldType::Text
        | FieldType::Textarea
        | FieldType::Markdown
        | FieldType::Slug
        | FieldType::Code
        | FieldType::Color
        | FieldType::Time => matches!(val, FieldValue::String(s) if s.trim().is_empty()),

        FieldType::Select
        | FieldType::Checkboxes
        | FieldType::Asset
        | FieldType::File
        | FieldType::Entries
        | FieldType::Terms => {
            if field.is_multiple() {
                matches!(val, FieldValue::List(items) if items.is_empty())
            } else {
                matches!(val, FieldValue::String(s) if s.trim().is_empty())
            }
        }

        FieldType::Replicator => matches!(val, FieldValue::Replicator(blocks) if blocks.is_empty()),

        FieldType::Aesop => matches!(val, FieldValue::Aesop(nodes) if is_aesop_empty(nodes)),

        FieldType::Group => matches!(val, FieldValue::Map(map) if map.is_empty()),

        FieldType::Number | FieldType::Toggle | FieldType::Date | FieldType::Link => false,
    }
}

fn is_aesop_empty(nodes: &[AesopNode]) -> bool {
    if nodes.is_empty() {
        return true;
    }
    !nodes.iter().any(|node| match node {
        AesopNode::Prose { node } => prose_has_non_whitespace_text(node, 0),
        AesopNode::Set { enabled, .. } => *enabled,
    })
}

fn prose_has_non_whitespace_text(node: &Value, depth: usize) -> bool {
    if depth >= 64 {
        return false;
    }
    let Some(obj) = node.as_object() else {
        return false;
    };
    if let Some(text) = obj.get("text").and_then(Value::as_str)
        && !text.trim().is_empty()
    {
        return true;
    }
    if obj.get("type").and_then(Value::as_str) == Some("image")
        && let Some(alt) = obj
            .get("attrs")
            .and_then(|a| a.get("alt"))
            .and_then(Value::as_str)
        && !alt.trim().is_empty()
    {
        return true;
    }
    if let Some(children) = obj.get("content").and_then(Value::as_array) {
        return children
            .iter()
            .any(|child| prose_has_non_whitespace_text(child, depth + 1));
    }
    false
}

fn validate_string_rules(
    s: &str,
    field: &FieldDefinition,
    field_path: &str,
    check_allowed_values: bool,
    ctx: &ValidationContext<'_>,
    diagnostics: &mut Vec<ValidationDiagnostic>,
) {
    let char_len = s.chars().count();

    for rule in &field.validate {
        match rule {
            ValidationRule::MinLength { value } => {
                if char_len < *value {
                    diagnostics.push(min_length_error(&ctx.file, field_path, *value, char_len, s));
                }
            }
            ValidationRule::MaxLength { value } => {
                if char_len > *value {
                    diagnostics.push(max_length_error(&ctx.file, field_path, *value, char_len, s));
                }
            }
            ValidationRule::Regex { pattern, message } => match compile_cached_regex(pattern) {
                Ok(re) => {
                    if !re.is_match(s) {
                        diagnostics.push(regex_error(
                            &ctx.file,
                            field_path,
                            pattern,
                            message.as_deref(),
                            s,
                        ));
                    }
                }
                Err(err) => {
                    diagnostics.push(schema_error(
                        &ctx.file,
                        Some(field_path.to_owned()),
                        pattern,
                        format!("Invalid regex pattern '{pattern}' on field '{}': {err}", field.handle),
                        "Fix the regular expression pattern in the blueprint schema.".to_owned(),
                    ));
                }
            },
            ValidationRule::Email => {
                if !is_valid_email(s) {
                    diagnostics.push(email_error(&ctx.file, field_path, s));
                }
            }
            ValidationRule::Phone => {
                if !is_valid_phone_number(s) {
                    diagnostics.push(phone_error(&ctx.file, field_path, s));
                }
            }
            ValidationRule::Url => {
                if !is_valid_url(s) {
                    diagnostics.push(url_error(&ctx.file, field_path, s));
                }
            }
            ValidationRule::AllowedValues { values }
                if check_allowed_values && !values.iter().any(|allowed| allowed == s) =>
            {
                diagnostics.push(enum_error(&ctx.file, field_path, values, s));
            }
            _ => {}
        }
    }
}

fn validate_number_field(
    field: &FieldDefinition,
    val: &FieldValue,
    field_path: &str,
    ctx: &ValidationContext<'_>,
    diagnostics: &mut Vec<ValidationDiagnostic>,
) {
    let integer_only = field
        .config
        .get("integer")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let num = match val {
        FieldValue::Integer(n) => {
            #[allow(clippy::cast_precision_loss)]
            {
                *n as f64
            }
        }
        FieldValue::Float(f) => {
            if !f.is_finite() {
                diagnostics.push(type_error(
                    &ctx.file,
                    field_path,
                    "finite number",
                    val.type_name(),
                    summarize_field_value(val),
                ));
                return;
            }
            if integer_only {
                diagnostics.push(type_error(
                    &ctx.file,
                    field_path,
                    "integer",
                    val.type_name(),
                    summarize_field_value(val),
                ));
                return;
            }
            *f
        }
        _ => {
            let expected = if integer_only { "integer" } else { "number" };
            diagnostics.push(type_error(
                &ctx.file,
                field_path,
                expected,
                val.type_name(),
                summarize_field_value(val),
            ));
            return;
        }
    };

    for rule in &field.validate {
        match rule {
            ValidationRule::Min { value } if num < *value => {
                diagnostics.push(min_value_error(
                    &ctx.file,
                    field_path,
                    *value,
                    summarize_field_value(val),
                ));
            }
            ValidationRule::Max { value } if num > *value => {
                diagnostics.push(max_value_error(
                    &ctx.file,
                    field_path,
                    *value,
                    summarize_field_value(val),
                ));
            }
            _ => {}
        }
    }

    if let Some(step) = field.config.get("step").and_then(Value::as_f64)
        && step.is_finite()
        && step > 0.0
    {
        let is_multiple = match val {
            FieldValue::Integer(n)
                if step.fract() == 0.0 && step < 9_223_372_036_854_775_808.0_f64 =>
            {
                #[allow(clippy::cast_possible_truncation)]
                let step_i64 = step as i64;
                *n % step_i64 == 0
            }
            _ => {
                let ratio = num / step;
                (ratio - ratio.round()).abs() <= 1e-9 * ratio.abs().max(1.0)
            }
        };
        if !is_multiple {
            diagnostics.push(multiple_of_error(
                &ctx.file,
                field_path,
                step,
                summarize_field_value(val),
            ));
        }
    }

    check_unique_in_collection(field, val, field_path, ctx, diagnostics);
}

fn validate_time_field(
    field: &FieldDefinition,
    val: &FieldValue,
    field_path: &str,
    ctx: &ValidationContext<'_>,
    diagnostics: &mut Vec<ValidationDiagnostic>,
) {
    let FieldValue::String(s) = val else {
        diagnostics.push(type_error(
            &ctx.file,
            field_path,
            "time string (HH:MM or HH:MM:SS)",
            val.type_name(),
            summarize_field_value(val),
        ));
        return;
    };
    if !is_valid_wall_clock_time(s) {
        diagnostics.push(time_format_error(&ctx.file, field_path, s));
        return;
    }

    let normalize_hms = |t: &str| -> String {
        if t.len() == 5 {
            format!("{t}:00")
        } else {
            t.to_owned()
        }
    };
    let norm = normalize_hms(s);
    if let Some(min_t) = field.config.get("min_time").and_then(Value::as_str)
        && is_valid_wall_clock_time(min_t)
        && norm < normalize_hms(min_t)
    {
        diagnostics.push(time_range_error(&ctx.file, field_path, "min_time", min_t, s));
    }
    if let Some(max_t) = field.config.get("max_time").and_then(Value::as_str)
        && is_valid_wall_clock_time(max_t)
        && norm > normalize_hms(max_t)
    {
        diagnostics.push(time_range_error(&ctx.file, field_path, "max_time", max_t, s));
    }
    validate_string_rules(s, field, field_path, true, ctx, diagnostics);
    check_unique_in_collection(field, val, field_path, ctx, diagnostics);
}

fn validate_file_field(
    field: &FieldDefinition,
    val: &FieldValue,
    field_path: &str,
    ctx: &ValidationContext<'_>,
    diagnostics: &mut Vec<ValidationDiagnostic>,
) {
    if field.is_multiple() {
        let FieldValue::List(items) = val else {
            diagnostics.push(type_error(
                &ctx.file,
                field_path,
                "list of file references",
                val.type_name(),
                summarize_field_value(val),
            ));
            return;
        };
        validate_item_bounds(field, items.len(), field_path, val, ctx, diagnostics);
        for (idx, item) in items.iter().enumerate() {
            let item_path = join_index_path(field_path, idx);
            match item {
                FieldValue::String(s) if !s.trim().is_empty() => {}
                FieldValue::String(_) => {
                    diagnostics.push(required_error(
                        &ctx.file,
                        &item_path,
                        &field.handle,
                        "non-empty file reference",
                        "\"\"",
                    ));
                }
                other => {
                    diagnostics.push(type_error(
                        &ctx.file,
                        &item_path,
                        "file reference string",
                        other.type_name(),
                        summarize_field_value(other),
                    ));
                }
            }
        }
    } else {
        match val {
            FieldValue::String(s) if !s.trim().is_empty() => {}
            FieldValue::String(_) => {
                diagnostics.push(required_error(
                    &ctx.file,
                    field_path,
                    &field.handle,
                    "non-empty file reference",
                    "\"\"",
                ));
            }
            other => {
                diagnostics.push(type_error(
                    &ctx.file,
                    field_path,
                    "file reference string",
                    other.type_name(),
                    summarize_field_value(other),
                ));
            }
        }
    }
}

fn validate_date_field(
    field: &FieldDefinition,
    val: &FieldValue,
    field_path: &str,
    ctx: &ValidationContext<'_>,
    diagnostics: &mut Vec<ValidationDiagnostic>,
) {
    let time_enabled = field
        .config
        .get("time_enabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let valid = if time_enabled {
        match val {
            FieldValue::DateTime(_) => true,
            FieldValue::Date(d) => {
                diagnostics.push(date_format_error(
                    &ctx.file,
                    field_path,
                    true,
                    &d.format("%Y-%m-%d").to_string(),
                ));
                false
            }
            FieldValue::String(s) => {
                if DateTime::parse_from_rfc3339(s).is_ok() {
                    true
                } else {
                    diagnostics.push(date_format_error(&ctx.file, field_path, true, s));
                    false
                }
            }
            _ => {
                diagnostics.push(type_error(
                    &ctx.file,
                    field_path,
                    "RFC 3339 date-time string",
                    val.type_name(),
                    summarize_field_value(val),
                ));
                false
            }
        }
    } else {
        match val {
            FieldValue::Date(_) => true,
            FieldValue::DateTime(dt) => {
                diagnostics.push(date_format_error(
                    &ctx.file,
                    field_path,
                    false,
                    &dt.to_rfc3339_opts(SecondsFormat::AutoSi, true),
                ));
                false
            }
            FieldValue::String(s) => {
                let is_range_mode =
                    field.config.get("mode").and_then(Value::as_str) == Some("range");
                if is_range_mode
                    && let Some((start_s, end_s)) = s.split_once("..")
                    && let (Some(start_d), Some(end_d)) =
                        (parse_strict_iso_date(start_s), parse_strict_iso_date(end_s))
                    && start_d <= end_d
                {
                    true
                } else if parse_strict_iso_date(s).is_some() {
                    true
                } else {
                    diagnostics.push(date_format_error(&ctx.file, field_path, false, s));
                    false
                }
            }
            _ => {
                diagnostics.push(type_error(
                    &ctx.file,
                    field_path,
                    "ISO date string (YYYY-MM-DD)",
                    val.type_name(),
                    summarize_field_value(val),
                ));
                false
            }
        }
    };

    if valid {
        check_unique_in_collection(field, val, field_path, ctx, diagnostics);
    }
}

fn validate_enum_field(
    field: &FieldDefinition,
    val: &FieldValue,
    field_path: &str,
    ctx: &ValidationContext<'_>,
    diagnostics: &mut Vec<ValidationDiagnostic>,
) {
    let allowed_options = resolve_allowed_options(field);

    if field.is_multiple() {
        let FieldValue::List(items) = val else {
            diagnostics.push(type_error(
                &ctx.file,
                field_path,
                "array of strings",
                val.type_name(),
                summarize_field_value(val),
            ));
            return;
        };

        validate_item_bounds(field, items.len(), field_path, val, ctx, diagnostics);

        let mut seen = HashSet::with_capacity(items.len());
        for (idx, item) in items.iter().enumerate() {
            let item_path = join_index_path(field_path, idx);
            let FieldValue::String(s) = item else {
                diagnostics.push(type_error(
                    &ctx.file,
                    &item_path,
                    "string",
                    item.type_name(),
                    summarize_field_value(item),
                ));
                continue;
            };
            if !seen.insert(s.as_str()) {
                diagnostics.push(unique_items_error(&ctx.file, &item_path, s));
            }
            if let Some(allowed) = &allowed_options
                && !allowed.iter().any(|opt| opt == s)
            {
                diagnostics.push(enum_error(&ctx.file, &item_path, allowed, s));
            }
            validate_string_rules(s, field, &item_path, false, ctx, diagnostics);
        }
        check_unique_in_collection(field, val, field_path, ctx, diagnostics);
    } else {
        let FieldValue::String(s) = val else {
            diagnostics.push(type_error(
                &ctx.file,
                field_path,
                "string",
                val.type_name(),
                summarize_field_value(val),
            ));
            return;
        };
        if let Some(allowed) = &allowed_options
            && !allowed.iter().any(|opt| opt == s)
        {
            diagnostics.push(enum_error(&ctx.file, field_path, allowed, s));
        }
        validate_string_rules(s, field, field_path, false, ctx, diagnostics);
        check_unique_in_collection(field, val, field_path, ctx, diagnostics);
    }
}

fn validate_reference_field(
    field: &FieldDefinition,
    val: &FieldValue,
    field_path: &str,
    ctx: &ValidationContext<'_>,
    diagnostics: &mut Vec<ValidationDiagnostic>,
) {
    if field.is_multiple() {
        let FieldValue::List(items) = val else {
            diagnostics.push(type_error(
                &ctx.file,
                field_path,
                "array of strings",
                val.type_name(),
                summarize_field_value(val),
            ));
            return;
        };

        validate_item_bounds(field, items.len(), field_path, val, ctx, diagnostics);

        let enforce_unique_items = matches!(field.field_type, FieldType::Entries | FieldType::Terms);
        let mut seen = HashSet::with_capacity(items.len());
        for (idx, item) in items.iter().enumerate() {
            let item_path = join_index_path(field_path, idx);
            let FieldValue::String(s) = item else {
                diagnostics.push(type_error(
                    &ctx.file,
                    &item_path,
                    "string",
                    item.type_name(),
                    summarize_field_value(item),
                ));
                continue;
            };
            if s.trim().is_empty() {
                diagnostics.push(min_length_error(&ctx.file, &item_path, 1, 0, s));
                continue;
            }
            if enforce_unique_items && !seen.insert(s.as_str()) {
                diagnostics.push(unique_items_error(&ctx.file, &item_path, s));
            }
            validate_string_rules(s, field, &item_path, true, ctx, diagnostics);
            check_single_referential(field, s, &item_path, ctx, diagnostics);
        }
        check_unique_in_collection(field, val, field_path, ctx, diagnostics);
    } else {
        let FieldValue::String(s) = val else {
            diagnostics.push(type_error(
                &ctx.file,
                field_path,
                "string",
                val.type_name(),
                summarize_field_value(val),
            ));
            return;
        };
        if s.trim().is_empty() {
            diagnostics.push(min_length_error(&ctx.file, field_path, 1, 0, s));
            return;
        }
        validate_string_rules(s, field, field_path, true, ctx, diagnostics);
        check_single_referential(field, s, field_path, ctx, diagnostics);
        check_unique_in_collection(field, val, field_path, ctx, diagnostics);
    }
}

fn check_single_referential(
    field: &FieldDefinition,
    target: &str,
    field_path: &str,
    ctx: &ValidationContext<'_>,
    diagnostics: &mut Vec<ValidationDiagnostic>,
) {
    let Some(lookup) = ctx.referential else {
        return;
    };

    match field.field_type {
        FieldType::Asset => {
            let disk = field
                .config
                .get("disk")
                .and_then(Value::as_str)
                .unwrap_or("public");
            let Some(info) = lookup.asset_info(disk, target) else {
                diagnostics.push(reference_not_found_error(
                    &ctx.file,
                    field_path,
                    "asset",
                    disk,
                    target,
                ));
                return;
            };

            let allowed_mimes: Vec<String> = field
                .validate
                .iter()
                .filter_map(|rule| match rule {
                    ValidationRule::AllowedMimeTypes { types } => Some(types.iter().cloned()),
                    _ => None,
                })
                .flatten()
                .collect();

            if !allowed_mimes.is_empty() {
                match info.mime_type.as_deref() {
                    Some(actual_mime) if mime_matches_any(actual_mime, &allowed_mimes) => {}
                    Some(actual_mime) => {
                        diagnostics.push(allowed_mime_types_error(
                            &ctx.file,
                            field_path,
                            &allowed_mimes,
                            actual_mime,
                        ));
                    }
                    None => {
                        diagnostics.push(allowed_mime_types_error(
                            &ctx.file,
                            field_path,
                            &allowed_mimes,
                            "unknown",
                        ));
                    }
                }
            }
        }

        FieldType::Entries => {
            let allowed_collections = extract_string_array_config(&field.config, "collections");
            if !lookup.entry_exists(target, &allowed_collections, &ctx.site) {
                let targets_csv = if allowed_collections.is_empty() {
                    "any collection".to_owned()
                } else {
                    allowed_collections.join(", ")
                };
                diagnostics.push(reference_not_found_error(
                    &ctx.file,
                    field_path,
                    "entry",
                    &targets_csv,
                    target,
                ));
            }
        }

        FieldType::Terms => {
            let allowed_taxonomies = extract_string_array_config(&field.config, "taxonomies");
            if !lookup.term_exists(target, &allowed_taxonomies, &ctx.site) {
                let targets_csv = if allowed_taxonomies.is_empty() {
                    "any taxonomy".to_owned()
                } else {
                    allowed_taxonomies.join(", ")
                };
                diagnostics.push(reference_not_found_error(
                    &ctx.file,
                    field_path,
                    "term",
                    &targets_csv,
                    target,
                ));
            }
        }

        _ => {}
    }
}

fn validate_link_field(
    field: &FieldDefinition,
    val: &FieldValue,
    field_path: &str,
    ctx: &ValidationContext<'_>,
    diagnostics: &mut Vec<ValidationDiagnostic>,
) {
    let FieldValue::Map(map) = val else {
        diagnostics.push(type_error(
            &ctx.file,
            field_path,
            "object",
            val.type_name(),
            summarize_field_value(val),
        ));
        return;
    };

    let kind_path = join_field_path(field_path, "kind");
    let kind = match map.get("kind") {
        Some(FieldValue::String(k)) if !k.trim().is_empty() => k.as_str(),
        Some(FieldValue::String(_)) | Some(FieldValue::Null) | None => {
            diagnostics.push(required_error(
                &ctx.file,
                &kind_path,
                "kind",
                "string",
                map.get("kind")
                    .map_or_else(|| "null".to_owned(), summarize_field_value)
                    .as_str(),
            ));
            return;
        }
        Some(other) => {
            diagnostics.push(type_error(
                &ctx.file,
                &kind_path,
                "string",
                other.type_name(),
                summarize_field_value(other),
            ));
            return;
        }
    };

    let allowed_kinds = ["url".to_owned(), "entry".to_owned(), "email".to_owned()];

    match kind {
        "url" => {
            let url_path = join_field_path(field_path, "url");
            match map.get("url") {
                Some(FieldValue::String(s)) if !s.trim().is_empty() => {
                    if !is_valid_url(s) {
                        diagnostics.push(url_error(&ctx.file, &url_path, s));
                    }
                }
                Some(FieldValue::String(s)) => {
                    diagnostics.push(required_error(&ctx.file, &url_path, "url", "string", s));
                }
                Some(FieldValue::Null) | None => {
                    diagnostics.push(required_error(&ctx.file, &url_path, "url", "string", "null"));
                }
                Some(other) => {
                    diagnostics.push(type_error(
                        &ctx.file,
                        &url_path,
                        "string",
                        other.type_name(),
                        summarize_field_value(other),
                    ));
                }
            }

            validate_optional_link_string(map.get("label"), field_path, "label", ctx, diagnostics);
            validate_optional_link_bool(map.get("new_tab"), field_path, "new_tab", ctx, diagnostics);

            if !ctx.allow_unknown_fields {
                flag_unknown_keys(
                    map,
                    &["kind", "url", "label", "new_tab"],
                    field_path,
                    "link (url)",
                    ctx,
                    diagnostics,
                );
            }
        }

        "entry" => {
            let entry_id_path = join_field_path(field_path, "entry_id");
            match map.get("entry_id") {
                Some(FieldValue::String(id)) if !id.trim().is_empty() => {
                    if let Some(lookup) = ctx.referential {
                        let allowed_collections =
                            extract_string_array_config(&field.config, "collections");
                        if !lookup.entry_exists(id, &allowed_collections, &ctx.site) {
                            let targets_csv = if allowed_collections.is_empty() {
                                "any collection".to_owned()
                            } else {
                                allowed_collections.join(", ")
                            };
                            diagnostics.push(reference_not_found_error(
                                &ctx.file,
                                &entry_id_path,
                                "entry",
                                &targets_csv,
                                id,
                            ));
                        }
                    }
                }
                Some(FieldValue::String(s)) => {
                    diagnostics.push(required_error(
                        &ctx.file,
                        &entry_id_path,
                        "entry_id",
                        "string",
                        s,
                    ));
                }
                Some(FieldValue::Null) | None => {
                    diagnostics.push(required_error(
                        &ctx.file,
                        &entry_id_path,
                        "entry_id",
                        "string",
                        "null",
                    ));
                }
                Some(other) => {
                    diagnostics.push(type_error(
                        &ctx.file,
                        &entry_id_path,
                        "string",
                        other.type_name(),
                        summarize_field_value(other),
                    ));
                }
            }

            validate_optional_link_string(map.get("label"), field_path, "label", ctx, diagnostics);
            validate_optional_link_bool(map.get("new_tab"), field_path, "new_tab", ctx, diagnostics);

            if !ctx.allow_unknown_fields {
                flag_unknown_keys(
                    map,
                    &["kind", "entry_id", "label", "new_tab"],
                    field_path,
                    "link (entry)",
                    ctx,
                    diagnostics,
                );
            }
        }

        "email" => {
            let email_path = join_field_path(field_path, "email");
            match map.get("email") {
                Some(FieldValue::String(addr)) if !addr.trim().is_empty() => {
                    if !is_valid_email(addr) {
                        diagnostics.push(email_error(&ctx.file, &email_path, addr));
                    }
                }
                Some(FieldValue::String(s)) => {
                    diagnostics.push(required_error(
                        &ctx.file,
                        &email_path,
                        "email",
                        "string",
                        s,
                    ));
                }
                Some(FieldValue::Null) | None => {
                    diagnostics.push(required_error(
                        &ctx.file,
                        &email_path,
                        "email",
                        "string",
                        "null",
                    ));
                }
                Some(other) => {
                    diagnostics.push(type_error(
                        &ctx.file,
                        &email_path,
                        "string",
                        other.type_name(),
                        summarize_field_value(other),
                    ));
                }
            }

            validate_optional_link_string(map.get("label"), field_path, "label", ctx, diagnostics);

            if !ctx.allow_unknown_fields {
                flag_unknown_keys(
                    map,
                    &["kind", "email", "label"],
                    field_path,
                    "link (email)",
                    ctx,
                    diagnostics,
                );
            }
        }

        other => {
            diagnostics.push(enum_error(&ctx.file, &kind_path, &allowed_kinds, other));
        }
    }
}

fn validate_optional_link_string(
    val: Option<&FieldValue>,
    parent_path: &str,
    key: &str,
    ctx: &ValidationContext<'_>,
    diagnostics: &mut Vec<ValidationDiagnostic>,
) {
    if let Some(v) = val
        && !matches!(v, FieldValue::Null | FieldValue::String(_))
    {
        let p = join_field_path(parent_path, key);
        diagnostics.push(type_error(
            &ctx.file,
            &p,
            "string",
            v.type_name(),
            summarize_field_value(v),
        ));
    }
}

fn validate_optional_link_bool(
    val: Option<&FieldValue>,
    parent_path: &str,
    key: &str,
    ctx: &ValidationContext<'_>,
    diagnostics: &mut Vec<ValidationDiagnostic>,
) {
    if let Some(v) = val
        && !matches!(v, FieldValue::Null | FieldValue::Bool(_))
    {
        let p = join_field_path(parent_path, key);
        diagnostics.push(type_error(
            &ctx.file,
            &p,
            "boolean",
            v.type_name(),
            summarize_field_value(v),
        ));
    }
}

fn flag_unknown_keys(
    map: &IndexMap<String, FieldValue>,
    allowed: &[&str],
    parent_path: &str,
    scope: &str,
    ctx: &ValidationContext<'_>,
    diagnostics: &mut Vec<ValidationDiagnostic>,
) {
    for (key, val) in map {
        if !allowed.contains(&key.as_str()) {
            let key_path = join_field_path(parent_path, key);
            diagnostics.push(unknown_field_error(
                &ctx.file,
                &key_path,
                key,
                scope,
                summarize_field_value(val),
            ));
        }
    }
}

fn validate_group_field(
    field: &FieldDefinition,
    val: &FieldValue,
    cond_ctx: &ConditionContext<'_>,
    field_path: &str,
    ctx: &ValidationContext<'_>,
    depth: usize,
    diagnostics: &mut Vec<ValidationDiagnostic>,
) {
    let next_depth = depth + 1;
    if next_depth > MAX_NESTING_DEPTH {
        diagnostics.push(schema_error(
            &ctx.file,
            Some(field_path.to_owned()),
            field.handle.as_str(),
            format!(
                "Schema container nesting depth exceeded maximum of {MAX_NESTING_DEPTH} at '{field_path}'."
            ),
            "Flatten deeply nested group or block definitions to stay within MAX_NESTING_DEPTH."
                .to_owned(),
        ));
        return;
    }

    let FieldValue::Map(child_map) = val else {
        diagnostics.push(type_error(
            &ctx.file,
            field_path,
            "object",
            val.type_name(),
            summarize_field_value(val),
        ));
        return;
    };

    let children = match resolve_group_children(field, ctx.fieldsets) {
        Ok(defs) => defs,
        Err(err) => {
            diagnostics.push(schema_error(
                &ctx.file,
                Some(field_path.to_owned()),
                &err.to_string(),
                format!("Group '{}' schema resolution failed: {err}", field.handle),
                "Fix the group 'fields' definition in the blueprint schema.".to_owned(),
            ));
            return;
        }
    };

    let child_cond_ctx = ConditionContext {
        root: cond_ctx.root,
        local: child_map,
    };

    let mut declared = HashSet::with_capacity(children.len());
    for child in &children {
        declared.insert(child.handle.as_str());
        let child_path = join_field_path(field_path, &child.handle);
        validate_value_at_depth(
            child,
            child_map.get(&child.handle),
            &child_cond_ctx,
            &child_path,
            ctx,
            next_depth,
            diagnostics,
        );
    }

    if !ctx.allow_unknown_fields {
        let scope = format!("group '{}'", field.handle);
        for (key, child_val) in child_map {
            if !declared.contains(key.as_str()) {
                let key_path = join_field_path(field_path, key);
                diagnostics.push(unknown_field_error(
                    &ctx.file,
                    &key_path,
                    key,
                    &scope,
                    summarize_field_value(child_val),
                ));
            }
        }
    }
}

fn validate_replicator_field(
    field: &FieldDefinition,
    val: &FieldValue,
    cond_ctx: &ConditionContext<'_>,
    field_path: &str,
    ctx: &ValidationContext<'_>,
    depth: usize,
    diagnostics: &mut Vec<ValidationDiagnostic>,
) {
    let FieldValue::Replicator(blocks_val) = val else {
        diagnostics.push(type_error(
            &ctx.file,
            field_path,
            "replicator",
            val.type_name(),
            summarize_field_value(val),
        ));
        return;
    };

    validate_item_bounds(field, blocks_val.len(), field_path, val, ctx, diagnostics);

    let next_depth = depth + 1;
    if !blocks_val.is_empty() && next_depth > MAX_NESTING_DEPTH {
        diagnostics.push(schema_error(
            &ctx.file,
            Some(field_path.to_owned()),
            field.handle.as_str(),
            format!(
                "Schema container nesting depth exceeded maximum of {MAX_NESTING_DEPTH} at '{field_path}'."
            ),
            "Flatten deeply nested group or block definitions to stay within MAX_NESTING_DEPTH."
                .to_owned(),
        ));
        return;
    }

    let allowed_blocks = match extract_optional_handle_list(&field.config, "blocks") {
        Ok(list) => list,
        Err(msg) => {
            diagnostics.push(schema_error(
                &ctx.file,
                Some(field_path.to_owned()),
                &msg,
                format!("Invalid config on replicator '{}': {msg}", field.handle),
                "Ensure 'config.blocks' is a list of block handle strings.".to_owned(),
            ));
            return;
        }
    };

    for (idx, block) in blocks_val.iter().enumerate() {
        let item_path = join_index_path(field_path, idx);

        if block.id.trim().is_empty() {
            let id_path = join_field_path(&item_path, "id");
            diagnostics.push(required_error(
                &ctx.file,
                &id_path,
                "id",
                "string",
                &block.id,
            ));
        }

        for (k, v) in &block.values {
            if RESERVED_REPLICATOR_KEYS.contains(&k.as_str()) {
                let key_path = join_field_path(&item_path, k);
                diagnostics.push(reserved_key_error(
                    &ctx.file,
                    &key_path,
                    k,
                    summarize_field_value(v),
                ));
            }
        }

        let type_path = join_field_path(&item_path, "type");
        if block.block_type.trim().is_empty() {
            diagnostics.push(required_error(
                &ctx.file,
                &type_path,
                "type",
                "string",
                &block.block_type,
            ));
            continue;
        }

        if let Some(allowed) = &allowed_blocks
            && !allowed.iter().any(|h| h == &block.block_type)
        {
            diagnostics.push(unknown_block_type_error(
                &ctx.file,
                &type_path,
                allowed,
                &block.block_type,
            ));
            continue;
        }

        let Some(block_bp) = ctx.blocks.get(&block.block_type) else {
            let known_allowed = allowed_blocks.clone().unwrap_or_else(|| {
                let mut keys: Vec<String> = ctx.blocks.keys().cloned().collect();
                keys.sort();
                keys
            });
            diagnostics.push(unknown_block_type_error(
                &ctx.file,
                &type_path,
                &known_allowed,
                &block.block_type,
            ));
            continue;
        };

        let cached_resolved = ctx
            .resolved_blueprints
            .and_then(|map| map.get(&block_bp.key()).or_else(|| map.get(&block.block_type)));
        let owned_resolved;
        let resolved: &[ResolvedField] = if let Some(cached) = cached_resolved {
            cached.as_slice()
        } else {
            match block_bp.resolve_fields(ctx.fieldsets, ctx.blocks) {
                Ok(fields) => {
                    owned_resolved = fields;
                    owned_resolved.as_slice()
                }
                Err(err) => {
                    diagnostics.push(schema_error(
                        &ctx.file,
                        Some(item_path),
                        &err.to_string(),
                        format!("Block '{}' schema resolution failed: {err}", block.block_type),
                        "Fix the block schema definition and retry.".to_owned(),
                    ));
                    continue;
                }
            }
        };

        let block_cond_ctx = ConditionContext {
            root: cond_ctx.root,
            local: &block.values,
        };

        let mut declared = HashSet::with_capacity(resolved.len());
        for rf in resolved {
            declared.insert(rf.field.handle.as_str());
            let child_path = join_field_path(&item_path, &rf.field.handle);
            validate_value_at_depth(
                &rf.field,
                block.values.get(&rf.field.handle),
                &block_cond_ctx,
                &child_path,
                ctx,
                next_depth,
                diagnostics,
            );
        }

        if !ctx.allow_unknown_fields {
            let scope = format!("block '{}'", block.block_type);
            for (key, v) in &block.values {
                if !RESERVED_REPLICATOR_KEYS.contains(&key.as_str())
                    && !declared.contains(key.as_str())
                {
                    let key_path = join_field_path(&item_path, key);
                    diagnostics.push(unknown_field_error(
                        &ctx.file,
                        &key_path,
                        key,
                        &scope,
                        summarize_field_value(v),
                    ));
                }
            }
        }
    }
}

fn validate_aesop_field(
    field: &FieldDefinition,
    val: &FieldValue,
    cond_ctx: &ConditionContext<'_>,
    field_path: &str,
    ctx: &ValidationContext<'_>,
    depth: usize,
    diagnostics: &mut Vec<ValidationDiagnostic>,
) {
    let FieldValue::Aesop(nodes) = val else {
        diagnostics.push(type_error(
            &ctx.file,
            field_path,
            "aesop",
            val.type_name(),
            summarize_field_value(val),
        ));
        return;
    };

    validate_item_bounds(field, nodes.len(), field_path, val, ctx, diagnostics);

    let allowed_sets = match extract_optional_handle_list(&field.config, "sets") {
        Ok(list) => list,
        Err(msg) => {
            diagnostics.push(schema_error(
                &ctx.file,
                Some(field_path.to_owned()),
                &msg,
                format!("Invalid config on aesop '{}': {msg}", field.handle),
                "Ensure 'config.sets' is a list of block handle strings.".to_owned(),
            ));
            return;
        }
    };

    let next_depth = depth + 1;

    for (idx, node) in nodes.iter().enumerate() {
        let item_path = join_index_path(field_path, idx);

        match node {
            AesopNode::Prose { node: prose_json } => {
                validate_prose_node(prose_json, &item_path, ctx, diagnostics);
            }
            AesopNode::Set {
                id,
                block_type,
                enabled: _,
                values,
            } => {
                if next_depth > MAX_NESTING_DEPTH {
                    diagnostics.push(schema_error(
                        &ctx.file,
                        Some(item_path),
                        block_type,
                        format!(
                            "Schema container nesting depth exceeded maximum of {MAX_NESTING_DEPTH} inside aesop field '{field_path}'."
                        ),
                        "Flatten deeply nested group or block definitions to stay within MAX_NESTING_DEPTH."
                            .to_owned(),
                    ));
                    return;
                }

                if id.trim().is_empty() {
                    let id_path = join_field_path(&item_path, "id");
                    diagnostics.push(required_error(&ctx.file, &id_path, "id", "string", id));
                }

                let type_path = join_field_path(&item_path, "type");
                if block_type.trim().is_empty() {
                    diagnostics.push(required_error(
                        &ctx.file,
                        &type_path,
                        "type",
                        "string",
                        block_type,
                    ));
                    continue;
                }

                if let Some(allowed) = &allowed_sets
                    && !allowed.iter().any(|h| h == block_type)
                {
                    diagnostics.push(unknown_block_type_error(
                        &ctx.file,
                        &type_path,
                        allowed,
                        block_type,
                    ));
                    continue;
                }

                let Some(block_bp) = ctx.blocks.get(block_type) else {
                    let known_allowed = allowed_sets.clone().unwrap_or_else(|| {
                        let mut keys: Vec<String> = ctx.blocks.keys().cloned().collect();
                        keys.sort();
                        keys
                    });
                    diagnostics.push(unknown_block_type_error(
                        &ctx.file,
                        &type_path,
                        &known_allowed,
                        block_type,
                    ));
                    continue;
                };

                let cached_resolved = ctx
                    .resolved_blueprints
                    .and_then(|map| map.get(&block_bp.key()).or_else(|| map.get(block_type)));
                let owned_resolved;
                let resolved: &[ResolvedField] = if let Some(cached) = cached_resolved {
                    cached.as_slice()
                } else {
                    match block_bp.resolve_fields(ctx.fieldsets, ctx.blocks) {
                        Ok(fields) => {
                            owned_resolved = fields;
                            owned_resolved.as_slice()
                        }
                        Err(err) => {
                            diagnostics.push(schema_error(
                                &ctx.file,
                                Some(item_path),
                                &err.to_string(),
                                format!("Aesop set '{block_type}' schema resolution failed: {err}"),
                                "Fix the block schema definition and retry.".to_owned(),
                            ));
                            continue;
                        }
                    }
                };

                let values_path = join_field_path(&item_path, "values");
                let set_cond_ctx = ConditionContext {
                    root: cond_ctx.root,
                    local: values,
                };

                let mut declared = HashSet::with_capacity(resolved.len());
                for rf in resolved {
                    declared.insert(rf.field.handle.as_str());
                    let child_path = join_field_path(&values_path, &rf.field.handle);
                    validate_value_at_depth(
                        &rf.field,
                        values.get(&rf.field.handle),
                        &set_cond_ctx,
                        &child_path,
                        ctx,
                        next_depth,
                        diagnostics,
                    );
                }

                if !ctx.allow_unknown_fields {
                    let scope = format!("block '{block_type}'");
                    for (key, v) in values {
                        if !declared.contains(key.as_str()) {
                            let key_path = join_field_path(&values_path, key);
                            diagnostics.push(unknown_field_error(
                                &ctx.file,
                                &key_path,
                                key,
                                &scope,
                                summarize_field_value(v),
                            ));
                        }
                    }
                }
            }
        }
    }
}

fn validate_prose_node(
    node: &Value,
    item_path: &str,
    ctx: &ValidationContext<'_>,
    diagnostics: &mut Vec<ValidationDiagnostic>,
) {
    let node_path = join_field_path(item_path, "node");
    let Some(obj) = node.as_object() else {
        diagnostics.push(type_error(
            &ctx.file,
            &node_path,
            "object",
            json_type_name(node),
            summarize_json_value(node),
        ));
        return;
    };

    let node_type_path = join_field_path(&node_path, "type");
    match obj.get("type") {
        Some(Value::String(s)) if !s.trim().is_empty() => {}
        Some(Value::String(s)) => {
            diagnostics.push(required_error(&ctx.file, &node_type_path, "type", "string", s));
        }
        Some(Value::Null) | None => {
            diagnostics.push(required_error(
                &ctx.file,
                &node_type_path,
                "type",
                "string",
                "null",
            ));
        }
        Some(other) => {
            diagnostics.push(type_error(
                &ctx.file,
                &node_type_path,
                "string",
                json_type_name(other),
                summarize_json_value(other),
            ));
        }
    }
}

fn validate_item_bounds(
    field: &FieldDefinition,
    len: usize,
    field_path: &str,
    val: &FieldValue,
    ctx: &ValidationContext<'_>,
    diagnostics: &mut Vec<ValidationDiagnostic>,
) {
    let mut min_bound: Option<usize> = field
        .config
        .get("min_items")
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok());
    let mut max_bound: Option<usize> = match (
        field
            .config
            .get("max_items")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok()),
        field
            .config
            .get("max_files")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok()),
    ) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };

    for rule in &field.validate {
        match rule {
            ValidationRule::MinItems { value } => {
                min_bound = Some(min_bound.map_or(*value, |prev| prev.max(*value)));
            }
            ValidationRule::MaxItems { value } => {
                max_bound = Some(max_bound.map_or(*value, |prev| prev.min(*value)));
            }
            _ => {}
        }
    }

    if let Some(min) = min_bound
        && len < min
    {
        diagnostics.push(min_items_error(
            &ctx.file,
            field_path,
            min,
            max_bound,
            len,
            summarize_field_value(val),
        ));
    }

    if let Some(max) = max_bound
        && len > max
    {
        diagnostics.push(max_items_error(
            &ctx.file,
            field_path,
            min_bound,
            max,
            len,
            summarize_field_value(val),
        ));
    }
}

fn check_unique_in_collection(
    field: &FieldDefinition,
    val: &FieldValue,
    field_path: &str,
    ctx: &ValidationContext<'_>,
    diagnostics: &mut Vec<ValidationDiagnostic>,
) {
    let has_unique = field
        .validate
        .iter()
        .any(|r| matches!(r, ValidationRule::UniqueInCollection));
    if !has_unique {
        return;
    }
    let (Some(lookup), Some(collection)) = (ctx.referential, ctx.collection.as_deref()) else {
        return;
    };

    if let Some(conflicting_id) = lookup.find_unique_conflict(
        collection,
        &ctx.site,
        &field.handle,
        val,
        ctx.entry_id.as_deref(),
    ) {
        diagnostics.push(unique_in_collection_error(
            &ctx.file,
            field_path,
            &field.handle,
            collection,
            &conflicting_id,
            summarize_field_value(val),
        ));
    }
}

fn resolve_allowed_options(field: &FieldDefinition) -> Option<Vec<String>> {
    let config_options: Option<Vec<String>> = field.config.get("options").and_then(|raw| {
        if let Some(arr) = raw.as_array() {
            Some(
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect(),
            )
        } else {
            raw.as_object()
                .map(|obj| obj.keys().cloned().collect())
        }
    });

    let mut effective = config_options;

    for rule in &field.validate {
        if let ValidationRule::AllowedValues { values } = rule {
            effective = Some(match effective {
                Some(prev) => prev
                    .into_iter()
                    .filter(|opt| values.iter().any(|v| v == opt))
                    .collect(),
                None => values.clone(),
            });
        }
    }

    effective
}

fn resolve_group_children(
    field: &FieldDefinition,
    fieldsets: &HashMap<String, Arc<Fieldset>>,
) -> Result<Vec<FieldDefinition>, BlueprintError> {
    let Some(raw_fields) = field.config.get("fields") else {
        return Ok(Vec::new());
    };
    let entries: Vec<BlueprintFieldEntry> =
        serde_json::from_value(raw_fields.clone()).map_err(|err| {
            BlueprintError::InvalidFieldConfig {
                handle: field.handle.clone(),
                message: format!("invalid group 'fields' definition: {err}"),
            }
        })?;

    let mut out = Vec::new();
    let mut active_fieldsets = Vec::new();
    let mut seen_handles = HashMap::new();
    expand_group_entries_into(
        &entries,
        &field.handle,
        "",
        fieldsets,
        &mut active_fieldsets,
        &mut seen_handles,
        0,
        &mut out,
    )?;
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn expand_group_entries_into(
    entries: &[BlueprintFieldEntry],
    owner_handle: &str,
    active_prefix: &str,
    fieldsets: &HashMap<String, Arc<Fieldset>>,
    active_fieldsets: &mut Vec<String>,
    seen_handles: &mut HashMap<String, String>,
    import_depth: usize,
    out: &mut Vec<FieldDefinition>,
) -> Result<(), BlueprintError> {
    for entry in entries {
        match entry {
            BlueprintFieldEntry::Inline(def) => {
                let mut cloned = def.clone();
                if !active_prefix.is_empty() {
                    cloned.handle = format!("{active_prefix}{}", cloned.handle);
                    cloned.show_when = cloned
                        .show_when
                        .as_ref()
                        .map(|c| c.with_prefix(active_prefix));
                    cloned.hide_when = cloned
                        .hide_when
                        .as_ref()
                        .map(|c| c.with_prefix(active_prefix));
                }
                let source = if active_prefix.is_empty() {
                    format!("group '{owner_handle}'")
                } else {
                    format!("group '{owner_handle}' (prefix '{active_prefix}')")
                };
                if let Some(first_source) = seen_handles.get(&cloned.handle) {
                    return Err(BlueprintError::DuplicateFieldHandle {
                        blueprint: format!("group '{owner_handle}'"),
                        handle: cloned.handle,
                        first_source: first_source.clone(),
                        second_source: source,
                    });
                }
                seen_handles.insert(cloned.handle.clone(), source);
                out.push(cloned);
            }
            BlueprintFieldEntry::Presentation(_) => {}
            BlueprintFieldEntry::Import { import, prefix } => {
                if let Some(pos) = active_fieldsets.iter().position(|h| h == import) {
                    let mut cycle = active_fieldsets[pos..].to_vec();
                    cycle.push(import.clone());
                    return Err(BlueprintError::CircularFieldsetImport { cycle });
                }
                let next_depth = import_depth + 1;
                if next_depth > MAX_IMPORT_DEPTH {
                    return Err(BlueprintError::MaxNestingDepthExceeded {
                        kind: "fieldset import",
                        max_depth: MAX_IMPORT_DEPTH,
                        context: owner_handle.to_owned(),
                    });
                }
                let fs = fieldsets.get(import).ok_or_else(|| {
                    BlueprintError::MissingFieldset {
                        handle: import.clone(),
                        referenced_by: owner_handle.to_owned(),
                    }
                })?;
                let seg = prefix.as_deref().unwrap_or("");
                let next_prefix = format!("{active_prefix}{seg}");
                active_fieldsets.push(import.clone());
                let res = expand_group_entries_into(
                    &fs.fields,
                    owner_handle,
                    &next_prefix,
                    fieldsets,
                    active_fieldsets,
                    seen_handles,
                    next_depth,
                    out,
                );
                active_fieldsets.pop();
                res?;
            }
        }
    }
    Ok(())
}

fn extract_optional_handle_list(
    config: &IndexMap<String, Value>,
    key: &str,
) -> Result<Option<Vec<String>>, String> {
    let Some(raw) = config.get(key) else {
        return Ok(None);
    };
    let Some(arr) = raw.as_array() else {
        return Err(format!("config.{key} must be an array of strings"));
    };
    let mut handles = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(s) = item.as_str() else {
            return Err(format!("config.{key} entries must be strings"));
        };
        handles.push(s.to_owned());
    }
    Ok(Some(handles))
}

fn extract_string_array_config(config: &IndexMap<String, Value>, key: &str) -> Vec<String> {
    config
        .get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn mime_matches_any(actual_mime: &str, allowed_patterns: &[String]) -> bool {
    let actual_norm = actual_mime
        .split(';')
        .next()
        .unwrap_or(actual_mime)
        .trim()
        .to_ascii_lowercase();

    allowed_patterns.iter().any(|pattern| {
        let pat_norm = pattern.trim().to_ascii_lowercase();
        if pat_norm == "*/*" {
            return !actual_norm.is_empty();
        }
        if let Some(prefix) = pat_norm.strip_suffix("/*") {
            actual_norm
                .split_once('/')
                .is_some_and(|(actual_type, _)| actual_type == prefix)
        } else {
            actual_norm == pat_norm
        }
    })
}

fn is_valid_email(raw: &str) -> bool {
    if raw.is_empty() || raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    let Some((local, domain)) = raw.split_once('@') else {
        return false;
    };
    if domain.contains('@') {
        return false;
    }
    if local.is_empty()
        || local.len() > 64
        || local.starts_with('.')
        || local.ends_with('.')
        || local.contains("..")
    {
        return false;
    }
    if domain.is_empty() || domain.len() > 253 || !domain.contains('.') {
        return false;
    }
    let labels: Vec<&str> = domain.split('.').collect();
    if labels.len() < 2 {
        return false;
    }
    for label in &labels {
        if label.is_empty() || label.len() > 63 {
            return false;
        }
        let bytes = label.as_bytes();
        if !bytes[0].is_ascii_alphanumeric() || !bytes[bytes.len() - 1].is_ascii_alphanumeric() {
            return false;
        }
        if !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
        {
            return false;
        }
    }
    let tld = labels[labels.len() - 1];
    tld.len() >= 2 && !tld.bytes().all(|b| b.is_ascii_digit())
}

fn is_valid_url(raw: &str) -> bool {
    if raw.is_empty() || raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    if let Some(rest) = raw
        .strip_prefix("https://")
        .or_else(|| raw.strip_prefix("http://"))
    {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        if authority.is_empty() {
            return false;
        }
        let host_port = match authority.rsplit_once('@') {
            Some((userinfo, hp)) => {
                if userinfo.is_empty()
                    || !userinfo.bytes().all(|b| {
                        b.is_ascii_alphanumeric()
                            || matches!(
                                b,
                                b'-' | b'.' | b'_' | b'~' | b'%' | b':' | b'!' | b'$' | b'&'
                                    | b'(' | b')' | b'*' | b'+' | b',' | b';' | b'='
                            )
                    })
                {
                    return false;
                }
                hp
            }
            None => authority,
        };
        if host_port.is_empty() {
            return false;
        }
        if let Some(inner) = host_port.strip_prefix('[') {
            // IPv6 literal `[::1]` or `[::1]:8080`
            let Some((addr, after)) = inner.split_once(']') else {
                return false;
            };
            if addr.parse::<std::net::Ipv6Addr>().is_err() {
                return false;
            }
            if let Some(port) = after.strip_prefix(':') {
                return port.parse::<u16>().is_ok_and(|p| p > 0);
            }
            return after.is_empty();
        }
        let host = match host_port.split_once(':') {
            Some((h, port)) => {
                if !port.parse::<u16>().is_ok_and(|p| p > 0) {
                    return false;
                }
                h
            }
            None => host_port,
        };
        if host.is_empty()
            || host.len() > 253
            || host.starts_with('.')
            || host.ends_with('.')
            || host.contains("..")
        {
            return false;
        }
        return host.split('.').all(|label| {
            let bytes = label.as_bytes();
            !bytes.is_empty()
                && bytes.len() <= 63
                && bytes[0].is_ascii_alphanumeric()
                && bytes[bytes.len() - 1].is_ascii_alphanumeric()
                && bytes
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
        });
    }

    if raw.starts_with('/') {
        // Reject protocol-relative `//evil.com` and backslash variants `/\evil.com`.
        return !raw.starts_with("//") && !raw.starts_with("/\\");
    }

    false
}

fn parse_strict_iso_date(s: &str) -> Option<NaiveDate> {
    let bytes = s.as_bytes();
    if bytes.len() != 10
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !bytes[..4].iter().all(u8::is_ascii_digit)
        || !bytes[5..7].iter().all(u8::is_ascii_digit)
        || !bytes[8..10].iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()
}

const fn json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn summarize_json_value(value: &Value) -> String {
    match value {
        Value::Null => "null".to_owned(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => crate::validation::diagnostic::truncate_actual(s),
        Value::Array(items) => format!("[{} items]", items.len()),
        Value::Object(map) => format!("{{{} keys}}", map.len()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use serde_json::json;

    use crate::schema::blueprint::{
        BlueprintFieldEntry, BlueprintSection, SectionPlacement, coerce_data_for_blueprint,
    };
    use crate::schema::condition::ConditionExpr;
    use crate::schema::field_value::CoercionOptions;
    use crate::validation::diagnostic::{DiagnosticCategory, DiagnosticSeverity};

    struct MockLookup {
        entries: HashMap<String, Vec<String>>, // collection -> ids/slugs
        terms: HashMap<String, Vec<String>>,   // taxonomy -> slugs/ids
        assets: HashMap<(String, String), AssetInfo>, // (disk, path) -> info
        unique_conflicts: HashMap<(String, String, String), String>, // (collection, handle, value) -> entry_id
    }

    impl MockLookup {
        fn new() -> Self {
            Self {
                entries: HashMap::new(),
                terms: HashMap::new(),
                assets: HashMap::new(),
                unique_conflicts: HashMap::new(),
            }
        }
    }

    impl ReferentialLookup for MockLookup {
        fn entry_exists(&self, id_or_slug: &str, allowed_collections: &[String], _site: &str) -> bool {
            if allowed_collections.is_empty() {
                self.entries
                    .values()
                    .any(|list| list.iter().any(|v| v == id_or_slug))
            } else {
                allowed_collections.iter().any(|col| {
                    self.entries
                        .get(col)
                        .is_some_and(|list| list.iter().any(|v| v == id_or_slug))
                })
            }
        }

        fn term_exists(&self, slug_or_id: &str, allowed_taxonomies: &[String], _site: &str) -> bool {
            if allowed_taxonomies.is_empty() {
                self.terms
                    .values()
                    .any(|list| list.iter().any(|v| v == slug_or_id))
            } else {
                allowed_taxonomies.iter().any(|tax| {
                    self.terms
                        .get(tax)
                        .is_some_and(|list| list.iter().any(|v| v == slug_or_id))
                })
            }
        }

        fn asset_info(&self, disk: &str, path: &str) -> Option<AssetInfo> {
            self.assets
                .get(&(disk.to_owned(), path.to_owned()))
                .cloned()
        }

        fn find_unique_conflict(
            &self,
            collection: &str,
            _site: &str,
            field_handle: &str,
            value: &FieldValue,
            exclude_entry_id: Option<&str>,
        ) -> Option<String> {
            let val_key = summarize_field_value(value);
            let conflict = self.unique_conflicts.get(&(
                collection.to_owned(),
                field_handle.to_owned(),
                val_key,
            ))?;
            if exclude_entry_id.is_some_and(|id| id == conflict) {
                None
            } else {
                Some(conflict.clone())
            }
        }
    }

    type SchemaBundle = (
        Blueprint,
        HashMap<String, Arc<Fieldset>>,
        HashMap<String, Arc<Blueprint>>,
    );

    fn fixture_a_schemas() -> SchemaBundle {
        let mut fieldsets = HashMap::new();
        fieldsets.insert(
            "social_meta".to_owned(),
            Arc::new(
                Fieldset::from_yaml_str(
                    r#"
handle: social_meta
title: Social Share Metadata
fields:
  - handle: share_image
    display: Share Image
    type: asset
    config:
      disk: public
    validate:
      - rule: allowed_mime_types
        types: ["image/*"]
  - handle: share_title
    display: Share Title
    type: text
    required: true
    show_when:
      truthy:
        field: share_image
"#,
                )
                .unwrap(),
            ),
        );
        fieldsets.insert(
            "seo".to_owned(),
            Arc::new(
                Fieldset::from_yaml_str(
                    r#"
handle: seo
title: SEO Settings
fields:
  - handle: title
    display: Meta Title
    type: text
    validate:
      - rule: max_length
        value: 60
  - handle: noindex
    display: Exclude from Search Engines
    type: toggle
    default: false
  - handle: canonical_url
    display: Canonical URL
    type: text
    required: true
    hide_when:
      equals:
        field: noindex
        value: true
    show_when:
      not:
        equals:
          field: root.featured
          value: false
    validate:
      - rule: url
  - import: social_meta
    prefix: og_
"#,
                )
                .unwrap(),
            ),
        );

        let mut blocks = HashMap::new();
        blocks.insert(
            "hero".to_owned(),
            Arc::new(
                Blueprint::from_yaml_str(
                    r#"
handle: hero
namespace: blocks
title: Hero Banner
sections:
  main:
    display: Main
    fields:
      - handle: headline
        display: Headline
        type: text
        required: true
      - handle: cta_label
        display: CTA Label
        type: text
      - handle: cta_url
        display: CTA URL
        type: text
        required: true
        show_when:
          truthy:
            field: cta_label
        validate:
          - rule: url
"#,
                )
                .unwrap(),
            ),
        );
        blocks.insert(
            "callout".to_owned(),
            Arc::new(
                Blueprint::from_yaml_str(
                    r#"
handle: callout
namespace: blocks
title: Callout Notice
sections:
  main:
    display: Main
    fields:
      - handle: tone
        display: Tone
        type: select
        required: true
        config:
          options: ["info", "warning", "tip"]
      - handle: caption
        display: Caption
        type: text
        required: true
"#,
                )
                .unwrap(),
            ),
        );

        let bp = Blueprint::from_yaml_str(
            r#"
handle: article
namespace: collections/articles
title: Article
sections:
  main:
    display: Main Content
    fields:
      - handle: title
        display: Title
        type: text
        required: true
        validate:
          - rule: min_length
            value: 3
          - rule: max_length
            value: 120
      - handle: slug
        display: Slug
        type: slug
        required: true
        validate:
          - rule: unique_in_collection
      - handle: subtitle
        display: Subtitle
        type: textarea
      - handle: summary_md
        display: Summary Markdown
        type: markdown
      - handle: snippet
        display: Code Snippet
        type: code
        validate:
          - rule: regex
            pattern: "^[A-Z0-9_]+$"
            message: "Use uppercase letters, digits, or underscores."
      - handle: content
        display: Body
        type: aesop
        required: true
        config:
          sets: ["callout"]
      - handle: blocks
        display: Page Builder Blocks
        type: replicator
        config:
          blocks: ["hero", "callout"]
        validate:
          - rule: max_items
            value: 10
      - handle: meta
        display: Contact Group
        type: group
        config:
          fields:
            - handle: author_name
              display: Author Name
              type: text
              required: true
            - handle: contact_email
              display: Contact Email
              type: text
              validate:
                - rule: email
  sidebar:
    display: Metadata
    placement: sidebar
    fields:
      - handle: featured
        display: Featured Post
        type: toggle
        default: false
      - handle: read_minutes
        display: Estimated Read Minutes
        type: number
        config:
          integer: true
        validate:
          - rule: min
            value: 1
          - rule: max
            value: 180
      - handle: ratio
        display: Aspect Ratio
        type: number
      - handle: category
        display: Category
        type: select
        required: true
        config:
          options: ["engineering", "design", "releases"]
        validate:
          - rule: allowed_values
            values: ["engineering", "design"]
      - handle: channels
        display: Distribution Channels
        type: checkboxes
        config:
          options: ["web", "rss", "newsletter"]
        validate:
          - rule: min_items
            value: 1
      - handle: publish_date
        display: Publish Date
        type: date
        config:
          time_enabled: false
      - handle: event_at
        display: Event Timestamp
        type: date
        config:
          time_enabled: true
      - handle: cover_image
        display: Cover Image
        type: asset
        config:
          disk: public
        validate:
          - rule: allowed_mime_types
            types: ["image/jpeg", "image/*"]
      - handle: authors
        display: Authors
        type: entries
        config:
          collections: ["authors"]
        validate:
          - rule: min_items
            value: 1
      - handle: tags
        display: Tags
        type: terms
        config:
          taxonomies: ["tags"]
      - handle: external_link
        display: Primary Link
        type: link
      - handle: accent_color
        display: Accent Color
        type: color
  seo:
    display: SEO & Social
    placement: sidebar
    fields:
      - import: seo
        prefix: seo_
"#,
        )
        .unwrap();

        (bp, fieldsets, blocks)
    }

    fn valid_fixture_a_json() -> IndexMap<String, Value> {
        let map: IndexMap<String, Value> = serde_json::from_value(json!({
            "title": "Hello Stoke",
            "slug": "hello-stoke",
            "subtitle": "Fast flat-file CMS",
            "summary_md": "# Summary\nBuilt in Rust.",
            "snippet": "STOKE_01",
            "content": [
                {
                    "kind": "prose",
                    "node": {
                        "type": "doc",
                        "content": [
                            { "type": "paragraph", "content": [{ "type": "text", "text": "Body prose." }] }
                        ]
                    }
                },
                {
                    "kind": "set",
                    "id": "01J00000000000000000000010",
                    "type": "callout",
                    "enabled": true,
                    "values": { "tone": "tip", "caption": "Useful note" }
                }
            ],
            "blocks": [
                {
                    "id": "01J00000000000000000000020",
                    "type": "hero",
                    "enabled": true,
                    "headline": "Welcome",
                    "cta_label": "Docs",
                    "cta_url": "/docs"
                }
            ],
            "meta": {
                "author_name": "Alice",
                "contact_email": "alice@example.com"
            },
            "featured": true,
            "read_minutes": 5,
            "ratio": 1.5,
            "category": "engineering",
            "channels": ["web", "rss"],
            "publish_date": "2026-12-01",
            "event_at": "2026-12-01T14:30:00Z",
            "cover_image": "heroes/cover.webp",
            "authors": ["01J_AUTHOR_1"],
            "tags": ["rust"],
            "external_link": {
                "kind": "url",
                "url": "https://stoke.rs",
                "label": "Website",
                "new_tab": true
            },
            "accent_color": "#C84E1D",
            "seo_noindex": false,
            "seo_canonical_url": "https://stoke.rs/articles/hello-stoke"
        }))
        .unwrap();
        map
    }

    fn populated_lookup() -> MockLookup {
        let mut lookup = MockLookup::new();
        lookup
            .entries
            .insert("authors".into(), vec!["01J_AUTHOR_1".into()]);
        lookup
            .entries
            .insert("articles".into(), vec!["other-article".into()]);
        lookup.terms.insert("tags".into(), vec!["rust".into()]);
        lookup.assets.insert(
            ("public".into(), "heroes/cover.webp".into()),
            AssetInfo {
                path: "heroes/cover.webp".into(),
                mime_type: Some("image/webp".into()),
            },
        );
        lookup.assets.insert(
            ("public".into(), "docs/manual.pdf".into()),
            AssetInfo {
                path: "docs/manual.pdf".into(),
                mime_type: Some("application/pdf".into()),
            },
        );
        lookup.unique_conflicts.insert(
            ("collections/articles".into(), "slug".into(), "taken-slug".into()),
            "01J_OTHER_ENTRY".into(),
        );
        lookup
    }

    #[test]
    fn validates_all_18_fieldtypes_cleanly_with_valid_payload() {
        let (bp, fieldsets, blocks) = fixture_a_schemas();
        let raw = valid_fixture_a_json();
        let (data, coercion_errs) =
            coerce_data_for_blueprint(raw, &bp, &fieldsets, &blocks, CoercionOptions::default());
        assert!(coercion_errs.is_empty(), "unexpected coercion errors: {coercion_errs:?}");

        let lookup = populated_lookup();
        let ctx = ValidationContext::new(&fieldsets, &blocks)
            .with_file("content/collections/articles/2026-12-01.hello-stoke.md")
            .with_collection("collections/articles")
            .with_entry_id("01J_CURRENT")
            .with_referential(&lookup);

        let diags = validate_data(&bp, &data, &ctx);
        assert!(diags.is_empty(), "expected zero diagnostics, got: {diags:#?}");
    }

    #[test]
    fn emits_exact_fixture_f_diagnostic_for_nested_replicator_url() {
        let (bp, fieldsets, blocks) = fixture_a_schemas();
        let mut raw = valid_fixture_a_json();
        raw.insert(
            "blocks".into(),
            json!([
                {
                    "id": "01J00000000000000000000020",
                    "type": "hero",
                    "enabled": true,
                    "headline": "First"
                },
                {
                    "id": "01J00000000000000000000021",
                    "type": "hero",
                    "enabled": true,
                    "headline": "Second",
                    "cta_label": "Read",
                    "cta_url": "not-a-url"
                }
            ]),
        );

        let (data, coercion_errs) =
            coerce_data_for_blueprint(raw, &bp, &fieldsets, &blocks, CoercionOptions::default());
        assert!(coercion_errs.is_empty());

        let lookup = populated_lookup();
        let ctx = ValidationContext::new(&fieldsets, &blocks)
            .with_file("content/collections/articles/2026-12-01.hello-stoke.md")
            .with_referential(&lookup);

        let diags = validate_data(&bp, &data, &ctx);
        assert_eq!(diags.len(), 1, "got: {diags:#?}");
        let json_diag = serde_json::to_value(&diags[0]).unwrap();
        assert_eq!(
            json_diag,
            json!({
                "severity": "error",
                "category": "validation",
                "file": "content/collections/articles/2026-12-01.hello-stoke.md",
                "field_path": "data.blocks[1].cta_url",
                "rule": "url",
                "expected": "Absolute https:// URL or site-relative /path",
                "actual": "not-a-url",
                "message": "Field 'data.blocks[1].cta_url' failed rule 'url': expected absolute https:// URL or site-relative /path, got 'not-a-url'.",
                "fix_hint": "Prefix with 'https://' for an external URL or start with '/' (not '//') for an internal route."
            })
        );
    }

    #[test]
    fn emits_nested_aesop_set_values_field_path() {
        let (bp, fieldsets, blocks) = fixture_a_schemas();
        let mut raw = valid_fixture_a_json();
        raw.insert(
            "content".into(),
            json!([
                { "kind": "prose", "node": { "type": "paragraph", "content": [{ "type": "text", "text": "Intro" }] } },
                { "kind": "prose", "node": { "type": "paragraph", "content": [{ "type": "text", "text": "More" }] } },
                {
                    "kind": "set",
                    "id": "01J00000000000000000000099",
                    "type": "callout",
                    "enabled": true,
                    "values": {
                        "tone": "tip"
                    }
                }
            ]),
        );

        let (data, coercion_errs) =
            coerce_data_for_blueprint(raw, &bp, &fieldsets, &blocks, CoercionOptions::default());
        assert!(coercion_errs.is_empty());

        let lookup = populated_lookup();
        let ctx = ValidationContext::new(&fieldsets, &blocks).with_referential(&lookup);
        let diags = validate_data(&bp, &data, &ctx);

        assert_eq!(diags.len(), 1);
        assert_eq!(
            diags[0].field_path.as_deref(),
            Some("data.content[2].values.caption")
        );
        assert_eq!(diags[0].rule, "required");
    }

    #[test]
    fn hidden_conditional_fields_bypass_required_and_value_rules_and_warn_in_strict_mode() {
        let (bp, fieldsets, blocks) = fixture_a_schemas();
        let mut raw = valid_fixture_a_json();
        // `seo_noindex: true` hides `seo_canonical_url` (which is required + rule: url).
        // Even with stale invalid value `"not-a-url"`, non-strict validation MUST pass.
        raw.insert("seo_noindex".into(), json!(true));
        raw.insert("seo_canonical_url".into(), json!("not-a-url"));
        // Also hide hero `cta_url` by omitting `cta_label` while leaving invalid `cta_url`.
        raw.insert(
            "blocks".into(),
            json!([
                {
                    "id": "01J00000000000000000000020",
                    "type": "hero",
                    "enabled": true,
                    "headline": "Welcome",
                    "cta_url": "not-a-url"
                }
            ]),
        );

        let (data, _) =
            coerce_data_for_blueprint(raw, &bp, &fieldsets, &blocks, CoercionOptions::default());
        let lookup = populated_lookup();

        let non_strict = ValidationContext::new(&fieldsets, &blocks).with_referential(&lookup);
        let diags = validate_data(&bp, &data, &non_strict);
        assert!(diags.is_empty(), "hidden fields must bypass rules: {diags:#?}");

        let strict = ValidationContext::new(&fieldsets, &blocks)
            .with_referential(&lookup)
            .with_strict(true);
        let strict_diags = validate_data(&bp, &data, &strict);
        assert_eq!(strict_diags.len(), 2, "expected 2 strict warnings: {strict_diags:#?}");
        assert!(strict_diags.iter().all(|d| {
            d.severity == DiagnosticSeverity::Warning && d.rule == "hidden_field_has_value"
        }));
        assert_eq!(
            strict_diags[0].field_path.as_deref(),
            Some("data.blocks[0].cta_url")
        );
        assert_eq!(
            strict_diags[1].field_path.as_deref(),
            Some("data.seo_canonical_url")
        );
    }

    #[test]
    fn aesop_required_rejects_empty_prose_and_disabled_sets() {
        let (bp, fieldsets, blocks) = fixture_a_schemas();
        let mut raw = valid_fixture_a_json();
        raw.insert(
            "content".into(),
            json!([
                { "kind": "prose", "node": { "type": "paragraph", "content": [{ "type": "text", "text": "   " }] } },
                {
                    "kind": "set",
                    "id": "01J00000000000000000000010",
                    "type": "callout",
                    "enabled": false,
                    "values": { "tone": "tip", "caption": "Hidden" }
                }
            ]),
        );

        let (data, _) =
            coerce_data_for_blueprint(raw, &bp, &fieldsets, &blocks, CoercionOptions::default());
        let lookup = populated_lookup();
        let ctx = ValidationContext::new(&fieldsets, &blocks).with_referential(&lookup);
        let diags = validate_data(&bp, &data, &ctx);

        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].field_path.as_deref(), Some("data.content"));
        assert_eq!(diags[0].rule, "required");
    }

    #[test]
    fn tests_unicode_scalar_lengths_urls_emails_slugs_colors_dates_and_bounds() {
        let (bp, fieldsets, blocks) = fixture_a_schemas();
        let mut raw = valid_fixture_a_json();
        // "🦀🦀" is 8 UTF-8 bytes but only 2 Unicode scalar chars (< min_length 3).
        raw.insert("title".into(), json!("🦀🦀"));
        raw.insert("slug".into(), json!("Bad_Slug!"));
        raw.insert("snippet".into(), json!("lowercase_bad"));
        raw.insert("read_minutes".into(), json!(0));
        raw.insert("ratio".into(), json!(1.5));
        raw.insert("category".into(), json!("releases")); // in config.options, excluded by AllowedValues!
        raw.insert("channels".into(), json!([]));
        raw.insert("publish_date".into(), json!("2026-12-01T14:30:00Z"));
        raw.insert("event_at".into(), json!("2026-12-01"));
        raw.insert("accent_color".into(), json!("#GGGGGG"));
        raw.insert("seo_canonical_url".into(), json!("//evil.com/phish"));
        raw.insert(
            "meta".into(),
            json!({
                "author_name": "Alice",
                "contact_email": "not-an-email"
            }),
        );

        // Coerce only non-failing or build FieldValues directly where coercion would reject dates.
        let mut data = FieldValue::from_json_value(&Value::Object(
            raw.into_iter().collect::<serde_json::Map<String, Value>>(),
        ))
        .unwrap();
        let FieldValue::Map(ref mut data_map) = data else {
            unreachable!();
        };
        // Upgrade content & blocks to Tier-2 for this test.
        let (coerced_content, _) = coerce_data_for_blueprint(
            valid_fixture_a_json()
                .into_iter()
                .filter(|(k, _)| k == "content" || k == "blocks")
                .collect(),
            &bp,
            &fieldsets,
            &blocks,
            CoercionOptions::default(),
        );
        data_map.insert("content".into(), coerced_content["content"].clone());
        data_map.insert("blocks".into(), coerced_content["blocks"].clone());

        let lookup = populated_lookup();
        let ctx = ValidationContext::new(&fieldsets, &blocks).with_referential(&lookup);
        let diags = validate_data(&bp, data_map, &ctx);

        let rules_by_path: HashMap<&str, &str> = diags
            .iter()
            .map(|d| (d.field_path.as_deref().unwrap(), d.rule.as_str()))
            .collect();

        assert_eq!(rules_by_path.get("data.title"), Some(&"min_length"));
        assert_eq!(rules_by_path.get("data.slug"), Some(&"slug_format"));
        assert_eq!(rules_by_path.get("data.snippet"), Some(&"regex"));
        assert_eq!(rules_by_path.get("data.read_minutes"), Some(&"min"));
        assert_eq!(rules_by_path.get("data.category"), Some(&"enum"));
        assert_eq!(rules_by_path.get("data.channels"), Some(&"min_items"));
        assert_eq!(rules_by_path.get("data.publish_date"), Some(&"date_format"));
        assert_eq!(rules_by_path.get("data.event_at"), Some(&"date_format"));
        assert_eq!(rules_by_path.get("data.accent_color"), Some(&"color_format"));
        assert_eq!(rules_by_path.get("data.seo_canonical_url"), Some(&"url"));
        assert_eq!(
            rules_by_path.get("data.meta.contact_email"),
            Some(&"email")
        );

        let regex_diag = diags.iter().find(|d| d.rule == "regex").unwrap();
        assert_eq!(
            regex_diag.fix_hint,
            "Use uppercase letters, digits, or underscores."
        );
    }

    #[test]
    fn tests_referential_lookup_entries_terms_assets_mime_wildcards_and_unique_conflicts() {
        let (bp, fieldsets, blocks) = fixture_a_schemas();
        let mut raw = valid_fixture_a_json();
        raw.insert("slug".into(), json!("taken-slug"));
        raw.insert("authors".into(), json!(["missing-author"]));
        raw.insert("tags".into(), json!(["missing-tag"]));
        raw.insert("cover_image".into(), json!("docs/manual.pdf"));

        let (data, _) =
            coerce_data_for_blueprint(raw, &bp, &fieldsets, &blocks, CoercionOptions::default());
        let lookup = populated_lookup();

        // Excluding conflicting entry ID clears unique error; different ID triggers it.
        let ctx = ValidationContext::new(&fieldsets, &blocks)
            .with_collection("collections/articles")
            .with_entry_id("01J_CURRENT")
            .with_referential(&lookup);

        let diags = validate_data(&bp, &data, &ctx);
        let by_path: HashMap<&str, (&str, DiagnosticCategory)> = diags
            .iter()
            .map(|d| (d.field_path.as_deref().unwrap(), (d.rule.as_str(), d.category)))
            .collect();

        assert_eq!(
            by_path.get("data.slug"),
            Some(&("unique_in_collection", DiagnosticCategory::Reference))
        );
        assert_eq!(
            by_path.get("data.authors[0]"),
            Some(&("reference_not_found", DiagnosticCategory::Reference))
        );
        assert_eq!(
            by_path.get("data.tags[0]"),
            Some(&("reference_not_found", DiagnosticCategory::Reference))
        );
        assert_eq!(
            by_path.get("data.cover_image"),
            Some(&("allowed_mime_types", DiagnosticCategory::Validation))
        );

        // Self-exclusion check + missing asset check.
        let mut raw2 = valid_fixture_a_json();
        raw2.insert("slug".into(), json!("taken-slug"));
        raw2.insert("cover_image".into(), json!("missing/image.png"));
        let (data2, _) =
            coerce_data_for_blueprint(raw2, &bp, &fieldsets, &blocks, CoercionOptions::default());

        let self_ctx = ValidationContext::new(&fieldsets, &blocks)
            .with_collection("collections/articles")
            .with_entry_id("01J_OTHER_ENTRY")
            .with_referential(&lookup);
        let self_diags = validate_data(&bp, &data2, &self_ctx);
        assert_eq!(self_diags.len(), 1);
        assert_eq!(self_diags[0].field_path.as_deref(), Some("data.cover_image"));
        assert_eq!(self_diags[0].rule, "reference_not_found");
        assert_eq!(self_diags[0].category, DiagnosticCategory::Reference);
    }

    #[test]
    fn tests_link_variants_and_unknown_field_and_reserved_key_handling() {
        let (bp, fieldsets, blocks) = fixture_a_schemas();
        let mut raw = valid_fixture_a_json();
        raw.insert(
            "external_link".into(),
            json!({
                "kind": "entry",
                "entry_id": "nonexistent-entry",
                "extra_prop": 123
            }),
        );
        raw.insert("undeclared_root_key".into(), json!("surprise"));

        let (mut data, _) =
            coerce_data_for_blueprint(raw, &bp, &fieldsets, &blocks, CoercionOptions::default());

        // Inject a reserved key inside block.values and an unknown key inside group.
        if let Some(FieldValue::Replicator(blks)) = data.get_mut("blocks") {
            blks[0]
                .values
                .insert("enabled".into(), FieldValue::Bool(false));
            blks[0]
                .values
                .insert("unknown_block_key".into(), FieldValue::Integer(1));
        }

        let lookup = populated_lookup();
        let ctx = ValidationContext::new(&fieldsets, &blocks).with_referential(&lookup);
        let diags = validate_data(&bp, &data, &ctx);

        let rules: HashMap<&str, &str> = diags
            .iter()
            .map(|d| (d.field_path.as_deref().unwrap(), d.rule.as_str()))
            .collect();

        assert_eq!(
            rules.get("data.external_link.entry_id"),
            Some(&"reference_not_found")
        );
        assert_eq!(
            rules.get("data.external_link.extra_prop"),
            Some(&"unknown_field")
        );
        assert_eq!(rules.get("data.undeclared_root_key"), Some(&"unknown_field"));
        assert_eq!(rules.get("data.blocks[0].enabled"), Some(&"reserved_key"));
        assert_eq!(
            rules.get("data.blocks[0].unknown_block_key"),
            Some(&"unknown_field")
        );

        // allow_unknown_fields suppresses unknown_field errors while preserving reserved_key/reference errors.
        let relaxed = ValidationContext::new(&fieldsets, &blocks)
            .with_referential(&lookup)
            .with_allow_unknown_fields(true);
        let relaxed_diags = validate_data(&bp, &data, &relaxed);
        assert!(relaxed_diags.iter().all(|d| d.rule != "unknown_field"));
        assert!(relaxed_diags.iter().any(|d| d.rule == "reserved_key"));
        assert!(relaxed_diags.iter().any(|d| d.rule == "reference_not_found"));
    }

    #[test]
    fn enforces_max_nesting_depth_for_recursive_groups_and_schema_failures() {
        let fieldsets = HashMap::new();
        let blocks = HashMap::new();
        let ctx = ValidationContext::new(&fieldsets, &blocks);

        // Build a manually constructed Group nested deeper than MAX_NESTING_DEPTH.
        let mut leaf = FieldDefinition {
            handle: "leaf".into(),
            display: "Leaf".into(),
            field_type: FieldType::Text,
            instructions: None,
            required: true,
            localizable: false,
            width: 100,
            default: None,
            validate: vec![],
            show_when: None,
            hide_when: None,
            config: IndexMap::new(),
        };
        let mut val = FieldValue::String("ok".into());

        for level in (0..=MAX_NESTING_DEPTH + 1).rev() {
            let mut cfg = IndexMap::new();
            cfg.insert(
                "fields".into(),
                serde_json::to_value(vec![BlueprintFieldEntry::Inline(leaf)]).unwrap(),
            );
            leaf = FieldDefinition {
                handle: format!("g{level}"),
                display: "Group".into(),
                field_type: FieldType::Group,
                instructions: None,
                required: false,
                localizable: false,
                width: 100,
                default: None,
                validate: vec![],
                show_when: None,
                hide_when: None,
                config: cfg,
            };
            let mut m = IndexMap::new();
            m.insert(
                if level == MAX_NESTING_DEPTH + 1 {
                    "leaf".to_owned()
                } else {
                    format!("g{}", level + 1)
                },
                val,
            );
            val = FieldValue::Map(m);
        }

        let root_map = IndexMap::new();
        let cond_ctx = ConditionContext {
            root: &root_map,
            local: &root_map,
        };
        let diags = validate_value(&leaf, Some(&val), &cond_ctx, "data.g0", &ctx);
        assert!(
            diags
                .iter()
                .any(|d| d.category == DiagnosticCategory::Schema && d.rule == "schema"),
            "expected max nesting depth schema diagnostic, got: {diags:#?}"
        );

        // Blueprint resolution failure emits a file-level Schema diagnostic.
        let mut sections = IndexMap::new();
        sections.insert(
            "main".to_owned(),
            BlueprintSection {
                display: "Main".into(),
                placement: SectionPlacement::Main,
                fields: vec![BlueprintFieldEntry::Import {
                    import: "missing_fs".into(),
                    prefix: None,
                }],
            },
        );
        let bad_bp = Blueprint {
            handle: "bad".into(),
            namespace: "collections/test".into(),
            title: "Bad".into(),
            description: None,
            icon: None,
            color: None,
            sections,
        };
        let bp_diags = validate_data(&bad_bp, &root_map, &ctx);
        assert_eq!(bp_diags.len(), 1);
        assert_eq!(bp_diags[0].category, DiagnosticCategory::Schema);
        assert_eq!(bp_diags[0].field_path, None);
    }

    #[test]
    fn tests_group_condition_context_root_vs_local_and_link_email() {
        let fieldsets = HashMap::new();
        let blocks = HashMap::new();
        let ctx = ValidationContext::new(&fieldsets, &blocks);

        let bp = Blueprint::from_yaml_str(
            r#"
handle: page
namespace: collections/pages
title: Page
sections:
  main:
    display: Main
    fields:
      - handle: enable_external
        display: Enable External
        type: toggle
      - handle: cta
        display: CTA
        type: group
        config:
          fields:
            - handle: local_flag
              display: Local Flag
              type: toggle
            - handle: email_link
              display: Email Link
              type: link
              required: true
              show_when:
                all:
                  conditions:
                    - truthy:
                        field: local_flag
                    - truthy:
                        field: root.enable_external
"#,
        )
        .unwrap();

        let mut cta_map = IndexMap::new();
        cta_map.insert("local_flag".into(), FieldValue::Bool(true));
        let mut bad_email_link = IndexMap::new();
        bad_email_link.insert("kind".into(), FieldValue::String("email".into()));
        bad_email_link.insert("email".into(), FieldValue::String("bad-email".into()));
        cta_map.insert("email_link".into(), FieldValue::Map(bad_email_link));

        let mut data = IndexMap::new();
        data.insert("enable_external".into(), FieldValue::Bool(true));
        data.insert("cta".into(), FieldValue::Map(cta_map));

        let diags = validate_data(&bp, &data, &ctx);
        assert_eq!(diags.len(), 1);
        assert_eq!(
            diags[0].field_path.as_deref(),
            Some("data.cta.email_link.email")
        );
        assert_eq!(diags[0].rule, "email");

        // Flip root.enable_external to false -> cta.email_link becomes hidden and passes!
        data.insert("enable_external".into(), FieldValue::Bool(false));
        let hidden_diags = validate_data(&bp, &data, &ctx);
        assert!(hidden_diags.is_empty());

        // Check Timezone / Date / Number integer coercion errors vs validation.
        let mut num_field = FieldDefinition {
            handle: "count".into(),
            display: "Count".into(),
            field_type: FieldType::Number,
            instructions: None,
            required: false,
            localizable: false,
            width: 100,
            default: None,
            validate: vec![ValidationRule::Max { value: 10.0 }],
            show_when: None,
            hide_when: None,
            config: IndexMap::new(),
        };
        num_field.config.insert("integer".into(), json!(true));
        let cond_ctx = ConditionContext {
            root: &data,
            local: &data,
        };
        let float_diags = validate_value(
            &num_field,
            Some(&FieldValue::Float(1.5)),
            &cond_ctx,
            "data.count",
            &ctx,
        );
        assert_eq!(float_diags.len(), 1);
        assert_eq!(float_diags[0].rule, "type");
        assert_eq!(float_diags[0].expected, "integer");

        let max_diags = validate_value(
            &num_field,
            Some(&FieldValue::Integer(11)),
            &cond_ctx,
            "data.count",
            &ctx,
        );
        assert_eq!(max_diags.len(), 1);
        assert_eq!(max_diags[0].rule, "max");

        // Check DateTime valid case.
        let mut dt_field = FieldDefinition {
            handle: "published_at".into(),
            display: "Published At".into(),
            field_type: FieldType::Date,
            instructions: None,
            required: false,
            localizable: false,
            width: 100,
            default: None,
            validate: vec![],
            show_when: None,
            hide_when: None,
            config: IndexMap::new(),
        };
        dt_field.config.insert("time_enabled".into(), json!(true));
        let dt_val = FieldValue::DateTime(
            chrono::Utc
                .with_ymd_and_hms(2026, 12, 1, 14, 30, 0)
                .unwrap(),
        );
        assert!(
            validate_value(&dt_field, Some(&dt_val), &cond_ctx, "data.published_at", &ctx)
                .is_empty()
        );
        let d_val = FieldValue::Date(NaiveDate::from_ymd_opt(2026, 12, 1).unwrap());
        let d_diags = validate_value(&dt_field, Some(&d_val), &cond_ctx, "data.published_at", &ctx);
        assert_eq!(d_diags.len(), 1);
        assert_eq!(d_diags[0].rule, "date_format");
    }

    #[test]
    fn tests_unused_condition_import_sanity() {
        // Ensure ConditionExpr::Truthy works cleanly in inline group defs.
        let fieldsets = HashMap::new();
        let blocks = HashMap::new();
        let ctx = ValidationContext::new(&fieldsets, &blocks);
        let root = IndexMap::new();
        let mut local = IndexMap::new();
        local.insert("flag".into(), FieldValue::Bool(false));
        let cond_ctx = ConditionContext {
            root: &root,
            local: &local,
        };
        let field = FieldDefinition {
            handle: "secret".into(),
            display: "Secret".into(),
            field_type: FieldType::Text,
            instructions: None,
            required: true,
            localizable: false,
            width: 100,
            default: None,
            validate: vec![],
            show_when: Some(ConditionExpr::Truthy {
                field: "flag".into(),
            }),
            hide_when: None,
            config: IndexMap::new(),
        };
        assert!(validate_value(&field, None, &cond_ctx, "data.secret", &ctx).is_empty());
    }

    #[test]
    fn tests_additional_edge_cases_max_length_max_items_options_map_aesop_prose_and_group_imports() {
        let mut fieldsets = HashMap::new();
        fieldsets.insert(
            "contact".to_owned(),
            Arc::new(
                Fieldset::from_yaml_str(
                    r#"
handle: contact
title: Contact
fields:
  - handle: email
    display: Email
    type: text
    required: true
    validate:
      - rule: email
      - rule: max_length
        value: 20
"#,
                )
                .unwrap(),
            ),
        );

        let mut blocks = HashMap::new();
        blocks.insert(
            "hero".to_owned(),
            Arc::new(
                Blueprint::from_yaml_str(
                    r#"
handle: hero
namespace: blocks
title: Hero
sections:
  main:
    display: Main
    fields:
      - handle: headline
        display: Headline
        type: text
        required: true
"#,
                )
                .unwrap(),
            ),
        );

        let ctx = ValidationContext::new(&fieldsets, &blocks);
        let empty_root = IndexMap::new();
        let cond_ctx = ConditionContext {
            root: &empty_root,
            local: &empty_root,
        };

        // 1. Direct validate_value on Group with unresolved Import inside config.fields.
        let mut group_cfg = IndexMap::new();
        group_cfg.insert(
            "fields".into(),
            json!([
                { "import": "contact", "prefix": "primary_" }
            ]),
        );
        let group_field = FieldDefinition {
            handle: "owner".into(),
            display: "Owner".into(),
            field_type: FieldType::Group,
            instructions: None,
            required: true,
            localizable: false,
            width: 100,
            default: None,
            validate: vec![],
            show_when: None,
            hide_when: None,
            config: group_cfg,
        };
        let mut owner_map = IndexMap::new();
        owner_map.insert(
            "primary_email".into(),
            FieldValue::String("very_long_invalid_email_string".into()),
        );
        let group_diags = validate_value(
            &group_field,
            Some(&FieldValue::Map(owner_map)),
            &cond_ctx,
            "data.owner",
            &ctx,
        );
        let group_rules: Vec<&str> = group_diags.iter().map(|d| d.rule.as_str()).collect();
        assert_eq!(group_rules, vec!["email", "max_length"]);
        assert_eq!(
            group_diags[0].field_path.as_deref(),
            Some("data.owner.primary_email")
        );

        // 2. Select with JSON object options + MaxItems on Replicator + unknown block + empty id.
        let mut sel_cfg = IndexMap::new();
        sel_cfg.insert(
            "options".into(),
            json!({ "alpha": "Alpha", "beta": "Beta" }),
        );
        let sel_field = FieldDefinition {
            handle: "choice".into(),
            display: "Choice".into(),
            field_type: FieldType::Select,
            instructions: None,
            required: false,
            localizable: false,
            width: 100,
            default: None,
            validate: vec![],
            show_when: None,
            hide_when: None,
            config: sel_cfg,
        };
        assert!(validate_value(
            &sel_field,
            Some(&FieldValue::String("alpha".into())),
            &cond_ctx,
            "data.choice",
            &ctx,
        )
        .is_empty());
        let sel_err = validate_value(
            &sel_field,
            Some(&FieldValue::String("gamma".into())),
            &cond_ctx,
            "data.choice",
            &ctx,
        );
        assert_eq!(sel_err.len(), 1);
        assert_eq!(sel_err[0].rule, "enum");

        // 3. Replicator max_items + unknown_block_type + empty id.
        let mut rep_cfg = IndexMap::new();
        rep_cfg.insert("blocks".into(), json!(["hero"]));
        let rep_field = FieldDefinition {
            handle: "blocks".into(),
            display: "Blocks".into(),
            field_type: FieldType::Replicator,
            instructions: None,
            required: false,
            localizable: false,
            width: 100,
            default: None,
            validate: vec![ValidationRule::MaxItems { value: 1 }],
            show_when: None,
            hide_when: None,
            config: rep_cfg,
        };
        let rep_val = FieldValue::Replicator(vec![
            crate::schema::field_value::ReplicatorBlock {
                id: String::new(),
                block_type: "unknown_blk".into(),
                enabled: true,
                values: IndexMap::new(),
            },
            crate::schema::field_value::ReplicatorBlock {
                id: "01J2".into(),
                block_type: "hero".into(),
                enabled: true,
                values: IndexMap::from([("headline".into(), FieldValue::String("Hi".into()))]),
            },
        ]);
        let rep_diags = validate_value(&rep_field, Some(&rep_val), &cond_ctx, "data.blocks", &ctx);
        let rep_rules: HashMap<&str, &str> = rep_diags
            .iter()
            .map(|d| (d.field_path.as_deref().unwrap(), d.rule.as_str()))
            .collect();
        assert_eq!(rep_rules.get("data.blocks"), Some(&"max_items"));
        assert_eq!(rep_rules.get("data.blocks[0].id"), Some(&"required"));
        assert_eq!(
            rep_rules.get("data.blocks[0].type"),
            Some(&"unknown_block_type")
        );

        // 4. Aesop invalid prose node + unknown set type.
        let mut aesop_cfg = IndexMap::new();
        aesop_cfg.insert("sets".into(), json!(["hero"]));
        let aesop_field = FieldDefinition {
            handle: "body".into(),
            display: "Body".into(),
            field_type: FieldType::Aesop,
            instructions: None,
            required: false,
            localizable: false,
            width: 100,
            default: None,
            validate: vec![],
            show_when: None,
            hide_when: None,
            config: aesop_cfg,
        };
        let aesop_val = FieldValue::Aesop(vec![
            AesopNode::Prose {
                node: json!({ "content": [] }),
            },
            AesopNode::Set {
                id: "01J3".into(),
                block_type: "not_allowed".into(),
                enabled: true,
                values: IndexMap::new(),
            },
        ]);
        let aesop_diags = validate_value(&aesop_field, Some(&aesop_val), &cond_ctx, "data.body", &ctx);
        let aesop_rules: HashMap<&str, &str> = aesop_diags
            .iter()
            .map(|d| (d.field_path.as_deref().unwrap(), d.rule.as_str()))
            .collect();
        assert_eq!(aesop_rules.get("data.body[0].node.type"), Some(&"required"));
        assert_eq!(
            aesop_rules.get("data.body[1].type"),
            Some(&"unknown_block_type")
        );

        // 5. Link url //evil.com and invalid kind.
        let link_field = FieldDefinition {
            handle: "cta".into(),
            display: "CTA".into(),
            field_type: FieldType::Link,
            instructions: None,
            required: false,
            localizable: false,
            width: 100,
            default: None,
            validate: vec![],
            show_when: None,
            hide_when: None,
            config: IndexMap::new(),
        };
        let bad_url_link = FieldValue::Map(IndexMap::from([
            ("kind".into(), FieldValue::String("url".into())),
            ("url".into(), FieldValue::String("//evil.com".into())),
        ]));
        let url_link_diags = validate_value(
            &link_field,
            Some(&bad_url_link),
            &cond_ctx,
            "data.cta",
            &ctx,
        );
        assert_eq!(url_link_diags.len(), 1);
        assert_eq!(url_link_diags[0].field_path.as_deref(), Some("data.cta.url"));
        assert_eq!(url_link_diags[0].rule, "url");

        let bad_kind_link = FieldValue::Map(IndexMap::from([(
            "kind".into(),
            FieldValue::String("ftp".into()),
        )]));
        let kind_diags = validate_value(
            &link_field,
            Some(&bad_kind_link),
            &cond_ctx,
            "data.cta",
            &ctx,
        );
        assert_eq!(kind_diags.len(), 1);
        assert_eq!(kind_diags[0].field_path.as_deref(), Some("data.cta.kind"));
        assert_eq!(kind_diags[0].rule, "enum");
    }

    #[test]
    fn unique_items_parity_rejects_duplicates_on_checkboxes_multi_select_entries_and_terms() {
        let fieldsets = HashMap::new();
        let blocks = HashMap::new();
        let ctx = ValidationContext::new(&fieldsets, &blocks);
        let empty = IndexMap::new();
        let cond_ctx = ConditionContext {
            root: &empty,
            local: &empty,
        };

        let make_field = |handle: &str, field_type: FieldType, config: IndexMap<String, Value>| {
            FieldDefinition {
                handle: handle.to_owned(),
                display: handle.to_owned(),
                field_type,
                instructions: None,
                required: false,
                localizable: false,
                width: 100,
                default: None,
                validate: vec![],
                show_when: None,
                hide_when: None,
                config,
            }
        };

        let list_ab = FieldValue::List(vec![
            FieldValue::String("a".into()),
            FieldValue::String("b".into()),
        ]);
        let list_aa = FieldValue::List(vec![
            FieldValue::String("a".into()),
            FieldValue::String("a".into()),
        ]);

        // Checkboxes
        let checkboxes_cfg = IndexMap::from([("options".into(), json!(["a", "b"]))]);
        let checkboxes_field = make_field("checks", FieldType::Checkboxes, checkboxes_cfg);
        assert!(
            validate_value(&checkboxes_field, Some(&list_ab), &cond_ctx, "data.checks", &ctx)
                .is_empty()
        );
        let diags = validate_value(&checkboxes_field, Some(&list_aa), &cond_ctx, "data.checks", &ctx);
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].severity, DiagnosticSeverity::Error);
        assert_eq!(diags[0].category, DiagnosticCategory::Validation);
        assert_eq!(diags[0].field_path.as_deref(), Some("data.checks[1]"));
        assert_eq!(diags[0].rule, "unique_items");
        assert_eq!(diags[0].expected, "Unique array items (no duplicates)");
        assert!(diags[0].fix_hint.starts_with("Remove duplicate item"));

        // Multi-Select
        let select_cfg = IndexMap::from([
            ("multiple".into(), json!(true)),
            ("options".into(), json!(["a", "b"])),
        ]);
        let select_field = make_field("choices", FieldType::Select, select_cfg);
        assert!(
            validate_value(&select_field, Some(&list_ab), &cond_ctx, "data.choices", &ctx)
                .is_empty()
        );
        let diags = validate_value(&select_field, Some(&list_aa), &cond_ctx, "data.choices", &ctx);
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].field_path.as_deref(), Some("data.choices[1]"));
        assert_eq!(diags[0].rule, "unique_items");

        // Entries (multi)
        let entries_cfg = IndexMap::from([("multiple".into(), json!(true))]);
        let entries_field = make_field("related", FieldType::Entries, entries_cfg);
        assert!(
            validate_value(&entries_field, Some(&list_ab), &cond_ctx, "data.related", &ctx)
                .is_empty()
        );
        let diags = validate_value(&entries_field, Some(&list_aa), &cond_ctx, "data.related", &ctx);
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].field_path.as_deref(), Some("data.related[1]"));
        assert_eq!(diags[0].rule, "unique_items");

        // Terms (multi)
        let terms_cfg = IndexMap::from([("multiple".into(), json!(true))]);
        let terms_field = make_field("tags", FieldType::Terms, terms_cfg);
        assert!(
            validate_value(&terms_field, Some(&list_ab), &cond_ctx, "data.tags", &ctx).is_empty()
        );
        let diags = validate_value(&terms_field, Some(&list_aa), &cond_ctx, "data.tags", &ctx);
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].field_path.as_deref(), Some("data.tags[1]"));
        assert_eq!(diags[0].rule, "unique_items");
    }

    #[test]
    fn number_step_multiple_of_parity_accepts_and_rejects_with_float_precision() {
        let fieldsets = HashMap::new();
        let blocks = HashMap::new();
        let ctx = ValidationContext::new(&fieldsets, &blocks);
        let empty = IndexMap::new();
        let cond_ctx = ConditionContext {
            root: &empty,
            local: &empty,
        };

        let make_num_field = |step: Value| FieldDefinition {
            handle: "amount".into(),
            display: "Amount".into(),
            field_type: FieldType::Number,
            instructions: None,
            required: false,
            localizable: false,
            width: 100,
            default: None,
            validate: vec![],
            show_when: None,
            hide_when: None,
            config: IndexMap::from([("step".into(), step)]),
        };

        // step: 0.5 -> accepts 1.5, rejects 1.3
        let step_half = make_num_field(json!(0.5));
        assert!(
            validate_value(
                &step_half,
                Some(&FieldValue::Float(1.5)),
                &cond_ctx,
                "data.amount",
                &ctx
            )
            .is_empty()
        );
        let rejected = validate_value(
            &step_half,
            Some(&FieldValue::Float(1.3)),
            &cond_ctx,
            "data.amount",
            &ctx,
        );
        assert_eq!(rejected.len(), 1);
        assert_eq!(rejected[0].severity, DiagnosticSeverity::Error);
        assert_eq!(rejected[0].category, DiagnosticCategory::Validation);
        assert_eq!(rejected[0].field_path.as_deref(), Some("data.amount"));
        assert_eq!(rejected[0].rule, "multiple_of");
        assert_eq!(rejected[0].expected, "Number that is a multiple of 0.5");
        assert_eq!(
            rejected[0].fix_hint,
            "Provide a number that is an exact multiple of 0.5."
        );

        // step: 0.1 -> accepts 0.3 despite binary float representation (0.3 / 0.1 = 2.9999999999999996)
        let step_tenth = make_num_field(json!(0.1));
        assert!(
            validate_value(
                &step_tenth,
                Some(&FieldValue::Float(0.3)),
                &cond_ctx,
                "data.amount",
                &ctx
            )
            .is_empty()
        );

        // Integer exact step parity
        let step_int = make_num_field(json!(5));
        assert!(
            validate_value(
                &step_int,
                Some(&FieldValue::Integer(15)),
                &cond_ctx,
                "data.amount",
                &ctx
            )
            .is_empty()
        );
        let int_rejected = validate_value(
            &step_int,
            Some(&FieldValue::Integer(12)),
            &cond_ctx,
            "data.amount",
            &ctx,
        );
        assert_eq!(int_rejected.len(), 1);
        assert_eq!(int_rejected[0].rule, "multiple_of");
    }

    #[test]
    fn allowed_mime_types_fails_closed_when_asset_mime_is_unknown() {
        let fieldsets = HashMap::new();
        let blocks = HashMap::new();
        let mut lookup = MockLookup::new();
        lookup.assets.insert(
            ("public".into(), "uploads/mystery.bin".into()),
            AssetInfo {
                path: "uploads/mystery.bin".into(),
                mime_type: None,
            },
        );
        let ctx = ValidationContext::new(&fieldsets, &blocks).with_referential(&lookup);
        let empty = IndexMap::new();
        let cond_ctx = ConditionContext {
            root: &empty,
            local: &empty,
        };

        let asset_field = FieldDefinition {
            handle: "hero".into(),
            display: "Hero".into(),
            field_type: FieldType::Asset,
            instructions: None,
            required: true,
            localizable: false,
            width: 100,
            default: None,
            validate: vec![ValidationRule::AllowedMimeTypes {
                types: vec!["image/png".into(), "image/webp".into()],
            }],
            show_when: None,
            hide_when: None,
            config: IndexMap::from([("disk".into(), json!("public"))]),
        };

        let diags = validate_value(
            &asset_field,
            Some(&FieldValue::String("uploads/mystery.bin".into())),
            &cond_ctx,
            "data.hero",
            &ctx,
        );
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].rule, "allowed_mime_types");
        assert_eq!(diags[0].actual, "unknown");
    }

    #[test]
    fn url_validation_rejects_invalid_ipv6_ports_userinfo_and_hyphen_labels() {
        assert!(is_valid_url("https://[::1]:8080/path"));
        assert!(is_valid_url("https://user:pass@example.com:443/docs"));
        assert!(is_valid_url("http://localhost:3000/preview"));
        assert!(is_valid_url("/docs/getting-started"));

        assert!(!is_valid_url("https://[not-ipv6]/"));
        assert!(!is_valid_url("https://[::1]:99999/"));
        assert!(!is_valid_url("https://example.com:0/"));
        assert!(!is_valid_url("https://example.com:70000/"));
        assert!(!is_valid_url("https://@example.com/"));
        assert!(!is_valid_url("https://user<script>@example.com/"));
        assert!(!is_valid_url("https://-bad.example.com/"));
        assert!(!is_valid_url("https://bad-.example.com/"));
        assert!(!is_valid_url("//evil.com/phish"));
        assert!(!is_valid_url("/\\evil.com"));
    }

    #[test]
    fn validate_value_detects_duplicate_handles_in_unresolved_group() {
        let fieldsets = HashMap::new();
        let blocks = HashMap::new();
        let ctx = ValidationContext::new(&fieldsets, &blocks);
        let empty = IndexMap::new();
        let cond_ctx = ConditionContext {
            root: &empty,
            local: &empty,
        };

        let dup_group = FieldDefinition {
            handle: "meta".into(),
            display: "Meta".into(),
            field_type: FieldType::Group,
            instructions: None,
            required: false,
            localizable: false,
            width: 100,
            default: None,
            validate: vec![],
            show_when: None,
            hide_when: None,
            config: IndexMap::from([(
                "fields".into(),
                json!([
                    { "handle": "label", "display": "Label 1", "type": "text" },
                    { "handle": "label", "display": "Label 2", "type": "text" }
                ]),
            )]),
        };

        let diags = validate_value(
            &dup_group,
            Some(&FieldValue::Map(IndexMap::new())),
            &cond_ctx,
            "data.meta",
            &ctx,
        );
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].category, DiagnosticCategory::Schema);
        assert_eq!(diags[0].rule, "schema");
    }
}
