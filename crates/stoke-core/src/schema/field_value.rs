//! Core recursive `FieldValue` AST, Tier-1 lossless serde, Tier-2 schema-aware coercion,
//! conditional truthiness/comparison semantics, and plain-text extraction.

use std::fmt;

use chrono::{DateTime, NaiveDate, SecondsFormat, Utc};
use indexmap::IndexMap;
use serde::de::{MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

/// Maximum characters included in sanitized `actual` summaries in [`CoercionError`].
const MAX_ACTUAL_SUMMARY_CHARS: usize = 120;

/// Maximum ProseMirror JSON tree depth walked by [`FieldValue::as_plain_text`].
const MAX_PROSEMIRROR_DEPTH: usize = 64;

/// Reserved top-level envelope keys on [`ReplicatorBlock`] that cannot appear in `block.values`.
pub const RESERVED_REPLICATOR_KEYS: [&str; 3] = ["id", "type", "enabled"];

/// Strongly-typed recursive representation of any CMS field value.
///
/// Uses a strict two-tier deserialization architecture (never `#[serde(untagged)]`):
/// - **Tier 1 (`Deserialize`, `from_json_value`):** 1:1 lossless mapping to the JSON / YAML 1.2
///   Core value model with zero heuristic guessing (`string` stays `String`, `[]` stays `List`).
/// - **Tier 2 ([`coerce_value_with_spec`], [`from_json_with_spec`], [`coerce_map_with_specs`]):**
///   Deterministic schema-driven upgrade into `Date`, `DateTime`, `Aesop`, `Replicator`, and nested
///   typed `Map`s.
#[derive(Debug, Clone, PartialEq)]
pub enum FieldValue {
    /// Explicit null / empty value.
    Null,
    /// Boolean scalar.
    Bool(bool),
    /// Signed 64-bit integer scalar.
    Integer(i64),
    /// Finite 64-bit floating-point scalar.
    Float(f64),
    /// Calendar date (`YYYY-MM-DD`).
    Date(NaiveDate),
    /// UTC timestamp (RFC 3339).
    DateTime(DateTime<Utc>),
    /// UTF-8 string scalar.
    String(String),
    /// Structured TipTap/ProseMirror document with optional inline Aesop block sets.
    Aesop(Vec<AesopNode>),
    /// Ordered modular page-builder blocks (Statamic Replicator / Craft Matrix).
    Replicator(Vec<ReplicatorBlock>),
    /// Ordered list of values (tags, multi-select, relation IDs, asset paths).
    List(Vec<FieldValue>),
    /// Nested field group or inline map with deterministic key order.
    Map(IndexMap<String, FieldValue>),
}

/// A single node inside a [`FieldValue::Aesop`] rich-text document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AesopNode {
    /// ProseMirror/TipTap JSON node (`doc`, `paragraph`, `heading`, `codeBlock`, etc.).
    Prose {
        /// Raw ProseMirror/TipTap JSON node object.
        node: Value,
    },
    /// Embedded structured block set referencing a block schema.
    Set {
        /// Unique block identifier (ULID).
        id: String,
        /// Block schema handle (serialized as `"type"`).
        #[serde(rename = "type")]
        block_type: String,
        /// Whether this set is active and included in rendering/search indexing.
        #[serde(default = "default_true")]
        enabled: bool,
        /// Nested field values belonging to this block set.
        values: IndexMap<String, FieldValue>,
    },
}

/// An ordered modular block inside a [`FieldValue::Replicator`] field.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReplicatorBlock {
    /// Unique block identifier (ULID).
    pub id: String,
    /// Block schema handle (serialized as `"type"`).
    #[serde(rename = "type")]
    pub block_type: String,
    /// Whether this block is active and included in rendering/search indexing.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Flattened block field values in deterministic key order.
    #[serde(flatten)]
    pub values: IndexMap<String, FieldValue>,
}

const fn default_true() -> bool {
    true
}

/// Errors produced during Tier-1 [`FieldValue`] conversions.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FieldValueError {
    /// Encountered `NaN`, `+Infinity`, or `-Infinity`.
    #[error("non-finite floating-point value is not supported in FieldValue")]
    NonFiniteFloat,

    /// A [`ReplicatorBlock`]'s `values` map contained a reserved envelope key (`id`, `type`, or `enabled`).
    #[error("replicator block values cannot contain reserved envelope key '{key}'")]
    ReservedBlockKey {
        /// The offending reserved key.
        key: String,
    },

    /// JSON conversion failed for another reason.
    #[error("failed to convert FieldValue to or from JSON: {0}")]
    JsonConversion(String),
}

/// Options controlling Tier-2 schema-aware coercion behavior.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CoercionOptions {
    /// Auto-generate ULIDs for Replicator/Aesop Set blocks missing `id`
    /// (`true` for MCP/CP input; `false` for strict validation/lint).
    pub generate_missing_block_ids: bool,
    /// Convert a plain Markdown string on an `aesop` field into `AesopNode::Prose` nodes
    /// when permitted by the field spec (`true` for MCP convenience input).
    pub parse_markdown_aesop: bool,
}

/// Structured field-path diagnostic emitted when Tier-2 coercion fails.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("field '{field_path}' failed rule '{rule}': {message}")]
pub struct CoercionError {
    /// Canonical dot/bracket path (e.g. `"data.blocks[1].cta_url"`).
    pub field_path: String,
    /// Machine-readable rule identifier (e.g. `"type"`, `"date_format"`, `"unknown_block_type"`).
    pub rule: String,
    /// Concise description of what was expected.
    pub expected: String,
    /// Sanitized summary of the actual value (truncated to <= 120 chars).
    pub actual: String,
    /// Complete human-readable diagnostic message.
    pub message: String,
    /// Direct, actionable repair instruction for editors and AI agents.
    pub fix_hint: String,
}

/// Composable Tier-2 coercion shape specification for a single field.
///
/// Downstream Blueprint and Fieldset parsers wrap this enum using their `&FieldDefinition`
/// metadata to drive deterministic Tier-2 coercion without cyclic dependencies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldCoercionSpec {
    /// UTF-8 string (`text`, `textarea`, `markdown`, `slug`, `code`, `color`, single `select`/`asset`/`entries`/`terms`).
    String,
    /// Boolean (`toggle`).
    Bool,
    /// Integer number (`number` with `integer: true`).
    Integer,
    /// General finite number (`number` with `integer: false`); keeps integers as `Integer`.
    Number,
    /// ISO calendar date (`date` with `time_enabled: false`), strict `YYYY-MM-DD`.
    Date,
    /// RFC 3339 timestamp (`date` with `time_enabled: true`), normalized to UTC.
    DateTime,
    /// List of strings (multi `select`, `checkboxes`, multi `asset`/`entries`/`terms`).
    StringList,
    /// Structured link object (`link`); requires `Map`.
    Link,
    /// Nested group (`group`); coerces declared keys and preserves unknown keys in Tier-1 form.
    Group(IndexMap<String, FieldCoercionSpec>),
    /// Ordered Replicator blocks (`replicator`).
    Replicator {
        /// When `Some`, maps allowed block handles to their child field coercion specs and rejects
        /// unknown block types with `unknown_block_type`. When `None`, coerces block envelopes
        /// without restricting block types.
        allowed_blocks: Option<IndexMap<String, IndexMap<String, FieldCoercionSpec>>>,
    },
    /// Structured Aesop rich-text document (`aesop`).
    Aesop {
        /// When `Some`, maps allowed set block handles to their child field coercion specs and
        /// rejects unknown set types with `unknown_block_type`. When `None`, coerces set envelopes
        /// without restricting set types.
        allowed_sets: Option<IndexMap<String, IndexMap<String, FieldCoercionSpec>>>,
        /// Permits plain Markdown string convenience input when `options.parse_markdown_aesop` is `true`.
        allow_markdown_input: bool,
    },
}

impl FieldValue {
    /// Returns a concise static type name suitable for diagnostics and error messages.
    #[must_use]
    pub const fn type_name(&self) -> &'static str {
        match self {
            Self::Null => "null",
            Self::Bool(_) => "boolean",
            Self::Integer(_) => "integer",
            Self::Float(_) => "float",
            Self::Date(_) => "date",
            Self::DateTime(_) => "date-time",
            Self::String(_) => "string",
            Self::Aesop(_) => "aesop",
            Self::Replicator(_) => "replicator",
            Self::List(_) => "array",
            Self::Map(_) => "object",
        }
    }

    /// Converts a `serde_json::Value` into a Tier-1 [`FieldValue`] with zero heuristic guessing.
    ///
    /// - Strings always become [`FieldValue::String`] (never guessed as `Date` or `DateTime`).
    /// - Arrays always become [`FieldValue::List`] (including `[]`; never guessed as `Aesop` or `Replicator`).
    /// - Objects preserve exact insertion order via `IndexMap`.
    pub fn from_json_value(value: &Value) -> Result<Self, FieldValueError> {
        match value {
            Value::Null => Ok(Self::Null),
            Value::Bool(b) => Ok(Self::Bool(*b)),
            Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    Ok(Self::Integer(i))
                } else if let Some(u) = n.as_u64() {
                    if let Ok(i) = i64::try_from(u) {
                        Ok(Self::Integer(i))
                    } else {
                        #[allow(clippy::cast_precision_loss)]
                        let f = u as f64;
                        if f.is_finite() {
                            Ok(Self::Float(f))
                        } else {
                            Err(FieldValueError::NonFiniteFloat)
                        }
                    }
                } else if let Some(f) = n.as_f64() {
                    if f.is_finite() {
                        Ok(Self::Float(f))
                    } else {
                        Err(FieldValueError::NonFiniteFloat)
                    }
                } else {
                    Err(FieldValueError::NonFiniteFloat)
                }
            }
            Value::String(s) => Ok(Self::String(s.clone())),
            Value::Array(items) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    out.push(Self::from_json_value(item)?);
                }
                Ok(Self::List(out))
            }
            Value::Object(map) => {
                let mut out = IndexMap::with_capacity(map.len());
                for (k, v) in map {
                    out.insert(k.clone(), Self::from_json_value(v)?);
                }
                Ok(Self::Map(out))
            }
        }
    }

    /// Converts this [`FieldValue`] into a natural untagged `serde_json::Value`.
    ///
    /// Rejects non-finite floating-point numbers with [`FieldValueError::NonFiniteFloat`].
    pub fn to_json_value(&self) -> Result<Value, FieldValueError> {
        match self {
            Self::Null => Ok(Value::Null),
            Self::Bool(b) => Ok(Value::Bool(*b)),
            Self::Integer(n) => Ok(Value::Number((*n).into())),
            Self::Float(f) => {
                if !f.is_finite() {
                    return Err(FieldValueError::NonFiniteFloat);
                }
                serde_json::Number::from_f64(*f)
                    .map(Value::Number)
                    .ok_or(FieldValueError::NonFiniteFloat)
            }
            Self::Date(d) => Ok(Value::String(d.format("%Y-%m-%d").to_string())),
            Self::DateTime(dt) => {
                Ok(Value::String(dt.to_rfc3339_opts(SecondsFormat::AutoSi, true)))
            }
            Self::String(s) => Ok(Value::String(s.clone())),
            Self::Aesop(nodes) => {
                let mut arr = Vec::with_capacity(nodes.len());
                for node in nodes {
                    match node {
                        AesopNode::Prose { node } => {
                            let mut obj = serde_json::Map::with_capacity(2);
                            obj.insert("kind".to_owned(), Value::String("prose".to_owned()));
                            obj.insert("node".to_owned(), node.clone());
                            arr.push(Value::Object(obj));
                        }
                        AesopNode::Set {
                            id,
                            block_type,
                            enabled,
                            values,
                        } => {
                            let mut vals = serde_json::Map::with_capacity(values.len());
                            for (k, v) in values {
                                vals.insert(k.clone(), v.to_json_value()?);
                            }
                            let mut obj = serde_json::Map::with_capacity(5);
                            obj.insert("kind".to_owned(), Value::String("set".to_owned()));
                            obj.insert("id".to_owned(), Value::String(id.clone()));
                            obj.insert("type".to_owned(), Value::String(block_type.clone()));
                            obj.insert("enabled".to_owned(), Value::Bool(*enabled));
                            obj.insert("values".to_owned(), Value::Object(vals));
                            arr.push(Value::Object(obj));
                        }
                    }
                }
                Ok(Value::Array(arr))
            }
            Self::Replicator(blocks) => {
                let mut arr = Vec::with_capacity(blocks.len());
                for block in blocks {
                    let mut obj = serde_json::Map::with_capacity(3 + block.values.len());
                    obj.insert("id".to_owned(), Value::String(block.id.clone()));
                    obj.insert("type".to_owned(), Value::String(block.block_type.clone()));
                    obj.insert("enabled".to_owned(), Value::Bool(block.enabled));
                    for (k, v) in &block.values {
                        if RESERVED_REPLICATOR_KEYS.contains(&k.as_str()) {
                            return Err(FieldValueError::ReservedBlockKey { key: k.clone() });
                        }
                        obj.insert(k.clone(), v.to_json_value()?);
                    }
                    arr.push(Value::Object(obj));
                }
                Ok(Value::Array(arr))
            }
            Self::List(items) => {
                let mut arr = Vec::with_capacity(items.len());
                for item in items {
                    arr.push(item.to_json_value()?);
                }
                Ok(Value::Array(arr))
            }
            Self::Map(map) => {
                let mut obj = serde_json::Map::with_capacity(map.len());
                for (k, v) in map {
                    obj.insert(k.clone(), v.to_json_value()?);
                }
                Ok(Value::Object(obj))
            }
        }
    }

    /// Evaluates strict conditional truthiness per R1.1 §1.2.
    ///
    /// - `Null`, `Bool(false)`, `Integer(0)`, `Float(0.0 | -0.0 | NaN)`, empty `String("")`,
    ///   empty `Aesop`/`Replicator`/`List`/`Map` are `false`.
    /// - Non-empty strings including `"0"` and `"false"` are `true` (strict, no PHP coercion).
    /// - Valid `Date` and `DateTime` values are always `true`.
    #[must_use]
    pub fn is_truthy(&self) -> bool {
        match self {
            Self::Null => false,
            Self::Bool(b) => *b,
            Self::Integer(n) => *n != 0,
            Self::Float(f) => *f != 0.0 && !f.is_nan(),
            Self::Date(_) | Self::DateTime(_) => true,
            Self::String(s) => !s.is_empty(),
            Self::Aesop(nodes) => !nodes.is_empty(),
            Self::Replicator(blocks) => !blocks.is_empty(),
            Self::List(items) => !items.is_empty(),
            Self::Map(map) => !map.is_empty(),
        }
    }

    /// Compares this [`FieldValue`] strictly against an expected `serde_json::Value` per R1.1 §1.2.
    ///
    /// Performs zero implicit cross-type coercion (`"42" != 42`, `"true" != true`, `true != 1`),
    /// while safely handling exact integral `Integer(42) == 42.0` within `2^53`, `Date` vs
    /// `"YYYY-MM-DD"`, and `DateTime` vs RFC 3339 normalized to UTC.
    #[must_use]
    pub fn matches_json_value(&self, expected: &Value) -> bool {
        match (self, expected) {
            (Self::Null, Value::Null) => true,
            (Self::Bool(a), Value::Bool(b)) => a == b,
            (Self::Integer(a), Value::Number(n)) => {
                if let Some(b) = n.as_i64() {
                    *a == b
                } else if let Some(u) = n.as_u64() {
                    i64::try_from(u).ok() == Some(*a)
                } else if let Some(f) = n.as_f64() {
                    #[allow(clippy::cast_precision_loss)]
                    let exact_match = f.is_finite()
                        && f.fract() == 0.0
                        && a.unsigned_abs() <= (1u64 << 53)
                        && (*a as f64) == f;
                    exact_match
                } else {
                    false
                }
            }
            (Self::Float(a), Value::Number(n)) => {
                if !a.is_finite() {
                    false
                } else if let Some(b) = n.as_i64() {
                    #[allow(clippy::cast_precision_loss)]
                    let exact_match = a.fract() == 0.0
                        && b.unsigned_abs() <= (1u64 << 53)
                        && *a == (b as f64);
                    exact_match
                } else if let Some(u) = n.as_u64() {
                    #[allow(clippy::cast_precision_loss)]
                    let exact_match = a.fract() == 0.0
                        && u <= (1u64 << 53)
                        && *a == (u as f64);
                    exact_match
                } else {
                    n.as_f64().is_some_and(|b| *a == b)
                }
            }
            (Self::Date(d), Value::String(s)) => parse_strict_iso_date(s) == Some(*d),
            (Self::DateTime(dt), Value::String(s)) => DateTime::parse_from_rfc3339(s)
                .ok()
                .map(|parsed| parsed.with_timezone(&Utc))
                == Some(*dt),
            (Self::String(a), Value::String(b)) => a == b,
            (
                Self::List(_) | Self::Map(_) | Self::Aesop(_) | Self::Replicator(_),
                Value::Array(_) | Value::Object(_),
            ) => self.to_json_value().is_ok_and(|val| val == *expected),
            _ => false,
        }
    }

    /// Extracts normalized plain text for full-text search indexing (FTS5 / PostgreSQL `tsvector`),
    /// reading-time calculations, and automatic excerpts per R1.1 §4.3.
    #[must_use]
    pub fn as_plain_text(&self) -> String {
        let mut parts = Vec::new();
        self.collect_plain_text(&mut parts);
        if parts.is_empty() {
            return String::new();
        }
        normalize_plain_text(&parts.join(" "))
    }

    fn collect_plain_text(&self, parts: &mut Vec<String>) {
        match self {
            Self::Null | Self::Bool(_) => {}
            Self::Integer(n) => parts.push(n.to_string()),
            Self::Float(f) => {
                if f.is_finite() {
                    parts.push(f.to_string());
                }
            }
            Self::Date(d) => parts.push(d.format("%Y-%m-%d").to_string()),
            Self::DateTime(dt) => parts.push(dt.to_rfc3339_opts(SecondsFormat::Secs, true)),
            Self::String(s) => {
                if !s.trim().is_empty() {
                    parts.push(s.clone());
                }
            }
            Self::Aesop(nodes) => {
                collect_aesop_nodes_plain_text(nodes, parts);
            }
            Self::Replicator(blocks) => {
                for block in blocks {
                    if block.enabled {
                        for val in block.values.values() {
                            val.collect_plain_text(parts);
                        }
                    }
                }
            }
            Self::List(items) => {
                for item in items {
                    item.collect_plain_text(parts);
                }
            }
            Self::Map(map) => {
                for (key, val) in map {
                    if key == "kind"
                        && matches!(
                            val,
                            Self::String(s) if matches!(s.as_str(), "url" | "entry" | "email")
                        )
                    {
                        continue;
                    }
                    val.collect_plain_text(parts);
                }
            }
        }
    }
}

impl Serialize for FieldValue {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            Self::Null => serializer.serialize_unit(),
            Self::Bool(b) => serializer.serialize_bool(*b),
            Self::Integer(n) => serializer.serialize_i64(*n),
            Self::Float(f) => {
                if !f.is_finite() {
                    return Err(serde::ser::Error::custom(
                        "non-finite floating-point value is not supported in FieldValue",
                    ));
                }
                serializer.serialize_f64(*f)
            }
            Self::Date(d) => serializer.serialize_str(&d.format("%Y-%m-%d").to_string()),
            Self::DateTime(dt) => {
                serializer.serialize_str(&dt.to_rfc3339_opts(SecondsFormat::AutoSi, true))
            }
            Self::String(s) => serializer.serialize_str(s),
            Self::Aesop(nodes) => nodes.serialize(serializer),
            Self::Replicator(blocks) => {
                for block in blocks {
                    if let Some(reserved) = block
                        .values
                        .keys()
                        .find(|k| RESERVED_REPLICATOR_KEYS.contains(&k.as_str()))
                    {
                        return Err(serde::ser::Error::custom(format!(
                            "replicator block values cannot contain reserved envelope key '{reserved}'"
                        )));
                    }
                }
                blocks.serialize(serializer)
            }
            Self::List(items) => items.serialize(serializer),
            Self::Map(map) => map.serialize(serializer),
        }
    }
}

struct FieldValueVisitor;

impl<'de> Visitor<'de> for FieldValueVisitor {
    type Value = FieldValue;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("any valid YAML/JSON field value")
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(FieldValue::Null)
    }

    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(FieldValue::Null)
    }

    fn visit_some<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(self)
    }

    fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
        Ok(FieldValue::Bool(v))
    }

    fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
        Ok(FieldValue::Integer(v))
    }

    fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E>
    where
        E: serde::de::Error,
    {
        if let Ok(i) = i64::try_from(v) {
            Ok(FieldValue::Integer(i))
        } else {
            #[allow(clippy::cast_precision_loss)]
            let f = v as f64;
            if f.is_finite() {
                Ok(FieldValue::Float(f))
            } else {
                Err(E::custom(
                    "unsigned integer value cannot be represented as a finite float",
                ))
            }
        }
    }

    fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E>
    where
        E: serde::de::Error,
    {
        if !v.is_finite() {
            return Err(E::custom(
                "non-finite floating-point value is not supported in FieldValue",
            ));
        }
        Ok(FieldValue::Float(v))
    }

    fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
        Ok(FieldValue::String(v.to_owned()))
    }

    fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
        Ok(FieldValue::String(v))
    }

    fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        let mut items = match seq.size_hint() {
            Some(hint) => Vec::with_capacity(hint.min(1024)),
            None => Vec::new(),
        };
        while let Some(item) = seq.next_element::<FieldValue>()? {
            items.push(item);
        }
        Ok(FieldValue::List(items))
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut entries = match map.size_hint() {
            Some(hint) => IndexMap::with_capacity(hint.min(1024)),
            None => IndexMap::new(),
        };
        while let Some((key, value)) = map.next_entry::<String, FieldValue>()? {
            entries.insert(key, value);
        }
        Ok(FieldValue::Map(entries))
    }
}

impl<'de> Deserialize<'de> for FieldValue {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(FieldValueVisitor)
    }
}

/// Coerces a Tier-1 [`FieldValue`] against a [`FieldCoercionSpec`] into its strongly-typed Tier-2
/// representation.
///
/// [`FieldValue::Null`] always passes through unchanged as `Ok(FieldValue::Null)` (requiredness is
/// enforced separately by the runtime validator after `show_when`/`hide_when` evaluation).
pub fn coerce_value_with_spec(
    raw: FieldValue,
    spec: &FieldCoercionSpec,
    field_path: &str,
    options: CoercionOptions,
) -> Result<FieldValue, Vec<CoercionError>> {
    if matches!(raw, FieldValue::Null) {
        return Ok(FieldValue::Null);
    }

    match spec {
        FieldCoercionSpec::String => match raw {
            FieldValue::String(s) => Ok(FieldValue::String(s)),
            other => Err(vec![type_error(field_path, "string", &other)]),
        },

        FieldCoercionSpec::Bool => match raw {
            FieldValue::Bool(b) => Ok(FieldValue::Bool(b)),
            other => Err(vec![type_error(field_path, "boolean", &other)]),
        },

        FieldCoercionSpec::Integer => match raw {
            FieldValue::Integer(n) => Ok(FieldValue::Integer(n)),
            FieldValue::Float(f) => {
                // `i64::MIN` (-2^63) and `2^63` are exact IEEE-754 f64 powers of two.
                #[allow(clippy::cast_precision_loss)]
                let min_i64_f64 = i64::MIN as f64;
                let exclusive_max_i64_f64 = 9_223_372_036_854_775_808.0_f64;
                if f.is_finite()
                    && f.fract() == 0.0
                    && f >= min_i64_f64
                    && f < exclusive_max_i64_f64
                {
                    #[allow(clippy::cast_possible_truncation)]
                    Ok(FieldValue::Integer(f as i64))
                } else {
                    Err(vec![type_error(
                        field_path,
                        "integer",
                        &FieldValue::Float(f),
                    )])
                }
            }
            other => Err(vec![type_error(field_path, "integer", &other)]),
        },

        FieldCoercionSpec::Number => match raw {
            FieldValue::Integer(n) => Ok(FieldValue::Integer(n)),
            FieldValue::Float(f) => {
                if f.is_finite() {
                    Ok(FieldValue::Float(f))
                } else {
                    Err(vec![CoercionError {
                        field_path: field_path.to_owned(),
                        rule: "type".to_owned(),
                        expected: "finite number".to_owned(),
                        actual: summarize_field_value(&FieldValue::Float(f)),
                        message: format!(
                            "Field '{field_path}' failed rule 'type': expected finite number, got non-finite float."
                        ),
                        fix_hint: format!("Provide a finite numeric value for '{field_path}'."),
                    }])
                }
            }
            other => Err(vec![type_error(field_path, "number", &other)]),
        },

        FieldCoercionSpec::Date => match raw {
            FieldValue::Date(d) => Ok(FieldValue::Date(d)),
            FieldValue::String(s) => {
                if let Some(d) = parse_strict_iso_date(&s) {
                    Ok(FieldValue::Date(d))
                } else {
                    let actual = truncate_summary(&s);
                    Err(vec![CoercionError {
                        field_path: field_path.to_owned(),
                        rule: "date_format".to_owned(),
                        expected: "ISO date YYYY-MM-DD".to_owned(),
                        actual: actual.clone(),
                        message: format!(
                            "Field '{field_path}' failed rule 'date_format': expected ISO date YYYY-MM-DD, got '{actual}'."
                        ),
                        fix_hint: "Format as 'YYYY-MM-DD' (e.g. '2026-12-01').".to_owned(),
                    }])
                }
            }
            other => Err(vec![type_error(
                field_path,
                "ISO date string (YYYY-MM-DD)",
                &other,
            )]),
        },

        FieldCoercionSpec::DateTime => match raw {
            FieldValue::DateTime(dt) => Ok(FieldValue::DateTime(dt)),
            FieldValue::String(s) => match DateTime::parse_from_rfc3339(&s) {
                Ok(parsed) => Ok(FieldValue::DateTime(parsed.with_timezone(&Utc))),
                Err(_) => {
                    let actual = truncate_summary(&s);
                    Err(vec![CoercionError {
                        field_path: field_path.to_owned(),
                        rule: "date_format".to_owned(),
                        expected: "RFC 3339 date-time".to_owned(),
                        actual: actual.clone(),
                        message: format!(
                            "Field '{field_path}' failed rule 'date_format': expected RFC 3339 date-time, got '{actual}'."
                        ),
                        fix_hint: "Format as 'YYYY-MM-DDTHH:MM:SSZ' (RFC 3339).".to_owned(),
                    }])
                }
            },
            other => Err(vec![type_error(
                field_path,
                "RFC 3339 date-time string",
                &other,
            )]),
        },

        FieldCoercionSpec::StringList => match raw {
            FieldValue::List(items) => {
                let mut out = Vec::with_capacity(items.len());
                let mut errors = Vec::new();
                for (idx, item) in items.into_iter().enumerate() {
                    match item {
                        FieldValue::String(s) => out.push(FieldValue::String(s)),
                        other => {
                            let item_path = format!("{field_path}[{idx}]");
                            errors.push(type_error(&item_path, "string", &other));
                        }
                    }
                }
                if errors.is_empty() {
                    Ok(FieldValue::List(out))
                } else {
                    Err(errors)
                }
            }
            other => Err(vec![type_error(field_path, "array of strings", &other)]),
        },

        FieldCoercionSpec::Link => match raw {
            FieldValue::Map(map) => Ok(FieldValue::Map(map)),
            other => Err(vec![type_error(field_path, "object", &other)]),
        },

        FieldCoercionSpec::Group(child_specs) => match raw {
            FieldValue::Map(map) => {
                let (coerced, errors) =
                    coerce_child_map(map, child_specs, field_path, options);
                if errors.is_empty() {
                    Ok(FieldValue::Map(coerced))
                } else {
                    Err(errors)
                }
            }
            other => Err(vec![type_error(field_path, "object", &other)]),
        },

        FieldCoercionSpec::Replicator { allowed_blocks } => {
            coerce_replicator(raw, allowed_blocks.as_ref(), field_path, options)
        }

        FieldCoercionSpec::Aesop {
            allowed_sets,
            allow_markdown_input,
        } => coerce_aesop(
            raw,
            allowed_sets.as_ref(),
            *allow_markdown_input,
            field_path,
            options,
        ),
    }
}

/// Decodes a `serde_json::Value` into Tier-1 [`FieldValue`] and immediately coerces it with `spec`.
pub fn from_json_with_spec(
    value: &Value,
    spec: &FieldCoercionSpec,
    field_path: &str,
    options: CoercionOptions,
) -> Result<FieldValue, Vec<CoercionError>> {
    let raw = FieldValue::from_json_value(value).map_err(|err| {
        vec![CoercionError {
            field_path: field_path.to_owned(),
            rule: "type".to_owned(),
            expected: "valid JSON value with finite numbers".to_owned(),
            actual: summarize_json_value(value),
            message: format!("Field '{field_path}' failed decoding: {err}."),
            fix_hint: format!("Provide a valid finite value for '{field_path}'."),
        }]
    })?;
    coerce_value_with_spec(raw, spec, field_path, options)
}

/// Coerces all keys declared in `specs` while preserving unknown keys in Tier-1 [`FieldValue`] form.
///
/// Always preserves exact `IndexMap` key insertion order for clean Git round-trips.
#[must_use]
pub fn coerce_map_with_specs(
    raw: IndexMap<String, Value>,
    specs: &IndexMap<String, FieldCoercionSpec>,
    root_prefix: &str,
    options: CoercionOptions,
) -> (IndexMap<String, FieldValue>, Vec<CoercionError>) {
    let mut out = IndexMap::with_capacity(raw.len());
    let mut errors = Vec::new();

    for (key, json_val) in raw {
        let field_path = join_field_path(root_prefix, &key);
        let tier1 = match FieldValue::from_json_value(&json_val) {
            Ok(v) => v,
            Err(err) => {
                errors.push(CoercionError {
                    field_path: field_path.clone(),
                    rule: "type".to_owned(),
                    expected: "valid JSON value with finite numbers".to_owned(),
                    actual: summarize_json_value(&json_val),
                    message: format!("Field '{field_path}' failed decoding: {err}."),
                    fix_hint: format!("Provide a valid finite value for '{field_path}'."),
                });
                continue;
            }
        };

        if let Some(spec) = specs.get(&key) {
            match coerce_value_with_spec(tier1, spec, &field_path, options) {
                Ok(coerced) => {
                    out.insert(key, coerced);
                }
                Err(errs) => errors.extend(errs),
            }
        } else {
            out.insert(key, tier1);
        }
    }

    (out, errors)
}

/// Converts a plain Markdown string into a sequence of [`AesopNode::Prose`] TipTap/ProseMirror JSON
/// nodes using a lightweight zero-dependency block splitter.
///
/// Supports:
/// - ATX headings (`#` through `######`)
/// - Fenced code blocks (```` ``` ```` with optional language identifier)
/// - Paragraphs separated by blank lines
#[must_use]
pub fn markdown_to_aesop_nodes(markdown: &str) -> Vec<AesopNode> {
    let normalized = if markdown.contains('\r') {
        markdown.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        markdown.to_owned()
    };

    let lines: Vec<&str> = normalized.lines().collect();
    let mut nodes = Vec::new();
    let mut idx = 0;

    while idx < lines.len() {
        let line = lines[idx];
        if line.trim().is_empty() {
            idx += 1;
            continue;
        }

        // 1. Fenced code block (` ``` ` or longer backtick run, up to 3 leading spaces).
        if let Some((fence_len, language)) = parse_code_fence_open(line) {
            idx += 1;
            let mut code_lines = Vec::new();
            while idx < lines.len() {
                if is_code_fence_close(lines[idx], fence_len) {
                    idx += 1;
                    break;
                }
                code_lines.push(lines[idx]);
                idx += 1;
            }
            let code_text = code_lines.join("\n");
            let mut node_obj = serde_json::Map::new();
            node_obj.insert("type".to_owned(), Value::String("codeBlock".to_owned()));
            if !language.is_empty() {
                let mut attrs = serde_json::Map::new();
                attrs.insert("language".to_owned(), Value::String(language));
                node_obj.insert("attrs".to_owned(), Value::Object(attrs));
            }
            if !code_text.is_empty() {
                node_obj.insert(
                    "content".to_owned(),
                    Value::Array(vec![prosemirror_text_node(code_text)]),
                );
            }
            nodes.push(AesopNode::Prose {
                node: Value::Object(node_obj),
            });
            continue;
        }

        // 2. ATX heading (`#`..`######` followed by space, tab, or end of line).
        if let Some((level, heading_text)) = parse_atx_heading(line) {
            let mut attrs = serde_json::Map::new();
            attrs.insert("level".to_owned(), Value::Number(level.into()));

            let mut node_obj = serde_json::Map::new();
            node_obj.insert("type".to_owned(), Value::String("heading".to_owned()));
            node_obj.insert("attrs".to_owned(), Value::Object(attrs));
            if !heading_text.is_empty() {
                node_obj.insert(
                    "content".to_owned(),
                    Value::Array(vec![prosemirror_text_node(heading_text)]),
                );
            }
            nodes.push(AesopNode::Prose {
                node: Value::Object(node_obj),
            });
            idx += 1;
            continue;
        }

        // 3. Paragraph lines until blank line, heading, or code fence.
        let mut para_lines = Vec::new();
        while idx < lines.len() {
            let current = lines[idx];
            if current.trim().is_empty()
                || parse_code_fence_open(current).is_some()
                || parse_atx_heading(current).is_some()
            {
                break;
            }
            para_lines.push(current.trim());
            idx += 1;
        }
        let para_text = para_lines.join(" ");
        if !para_text.is_empty() {
            let mut node_obj = serde_json::Map::new();
            node_obj.insert("type".to_owned(), Value::String("paragraph".to_owned()));
            node_obj.insert(
                "content".to_owned(),
                Value::Array(vec![prosemirror_text_node(para_text)]),
            );
            nodes.push(AesopNode::Prose {
                node: Value::Object(node_obj),
            });
        }
    }

    nodes
}

fn coerce_child_map(
    map: IndexMap<String, FieldValue>,
    child_specs: &IndexMap<String, FieldCoercionSpec>,
    parent_path: &str,
    options: CoercionOptions,
) -> (IndexMap<String, FieldValue>, Vec<CoercionError>) {
    let mut out = IndexMap::with_capacity(map.len());
    let mut errors = Vec::new();

    for (key, val) in map {
        if let Some(child_spec) = child_specs.get(&key) {
            let child_path = join_field_path(parent_path, &key);
            match coerce_value_with_spec(val, child_spec, &child_path, options) {
                Ok(coerced) => {
                    out.insert(key, coerced);
                }
                Err(errs) => errors.extend(errs),
            }
        } else {
            out.insert(key, val);
        }
    }

    (out, errors)
}

fn coerce_replicator(
    raw: FieldValue,
    allowed_blocks: Option<&IndexMap<String, IndexMap<String, FieldCoercionSpec>>>,
    field_path: &str,
    options: CoercionOptions,
) -> Result<FieldValue, Vec<CoercionError>> {
    match raw {
        FieldValue::Replicator(blocks) => {
            let mut out = Vec::with_capacity(blocks.len());
            let mut errors = Vec::new();

            for (idx, block) in blocks.into_iter().enumerate() {
                let item_path = format!("{field_path}[{idx}]");
                let id = if block.id.trim().is_empty() {
                    if options.generate_missing_block_ids {
                        ulid::Ulid::generate().to_string()
                    } else {
                        errors.push(missing_block_id_error(&item_path));
                        block.id
                    }
                } else {
                    block.id
                };

                if block.block_type.trim().is_empty() {
                    errors.push(type_error(
                        &format!("{item_path}.type"),
                        "non-empty string",
                        &FieldValue::String(block.block_type),
                    ));
                    continue;
                }

                for (k, v) in &block.values {
                    if RESERVED_REPLICATOR_KEYS.contains(&k.as_str()) {
                        let key_path = join_field_path(&item_path, k);
                        errors.push(CoercionError {
                            field_path: key_path.clone(),
                            rule: "reserved_key".to_owned(),
                            expected: "Field handle other than reserved block envelope keys [id, type, enabled]"
                                .to_owned(),
                            actual: summarize_field_value(v),
                            message: format!(
                                "Field '{key_path}' failed rule 'reserved_key': '{k}' is reserved for the Replicator block envelope."
                            ),
                            fix_hint: format!(
                                "Remove '{k}' from block values or rename the block field in blocks/."
                            ),
                        });
                    }
                }

                let values = match allowed_blocks {
                    Some(allowed_map) => {
                        if let Some(child_specs) = allowed_map.get(&block.block_type) {
                            let (coerced_vals, child_errs) =
                                coerce_child_map(block.values, child_specs, &item_path, options);
                            errors.extend(child_errs);
                            coerced_vals
                        } else {
                            errors.push(unknown_block_type_error(
                                &format!("{item_path}.type"),
                                &block.block_type,
                                allowed_map,
                            ));
                            block.values
                        }
                    }
                    None => block.values,
                };

                out.push(ReplicatorBlock {
                    id,
                    block_type: block.block_type,
                    enabled: block.enabled,
                    values,
                });
            }

            if errors.is_empty() {
                Ok(FieldValue::Replicator(out))
            } else {
                Err(errors)
            }
        }

        FieldValue::List(items) => {
            let mut out = Vec::with_capacity(items.len());
            let mut errors = Vec::new();

            for (idx, item) in items.into_iter().enumerate() {
                let item_path = format!("{field_path}[{idx}]");
                let FieldValue::Map(mut map) = item else {
                    errors.push(type_error(&item_path, "object", &item));
                    continue;
                };

                let block_type = match map.shift_remove("type") {
                    Some(FieldValue::String(s)) if !s.trim().is_empty() => Some(s),
                    Some(FieldValue::Null) | None => {
                        errors.push(required_error(&format!("{item_path}.type"), "type", "string"));
                        None
                    }
                    Some(other) => {
                        errors.push(type_error(
                            &format!("{item_path}.type"),
                            "non-empty string",
                            &other,
                        ));
                        None
                    }
                };

                let id = match map.shift_remove("id") {
                    Some(FieldValue::String(s)) if !s.trim().is_empty() => Some(s),
                    Some(FieldValue::String(_)) | Some(FieldValue::Null) | None => {
                        if options.generate_missing_block_ids {
                            Some(ulid::Ulid::generate().to_string())
                        } else {
                            errors.push(missing_block_id_error(&item_path));
                            None
                        }
                    }
                    Some(other) => {
                        errors.push(type_error(
                            &format!("{item_path}.id"),
                            "non-empty string",
                            &other,
                        ));
                        None
                    }
                };

                let enabled = match map.shift_remove("enabled") {
                    None => Some(true),
                    Some(FieldValue::Bool(b)) => Some(b),
                    Some(other) => {
                        errors.push(type_error(&format!("{item_path}.enabled"), "boolean", &other));
                        None
                    }
                };

                let coerced_values = match (&block_type, allowed_blocks) {
                    (Some(bt), Some(allowed_map)) => {
                        if let Some(child_specs) = allowed_map.get(bt) {
                            let (vals, child_errs) =
                                coerce_child_map(map, child_specs, &item_path, options);
                            errors.extend(child_errs);
                            vals
                        } else {
                            errors.push(unknown_block_type_error(
                                &format!("{item_path}.type"),
                                bt,
                                allowed_map,
                            ));
                            map
                        }
                    }
                    _ => map,
                };

                if let (Some(id), Some(block_type), Some(enabled)) = (id, block_type, enabled) {
                    out.push(ReplicatorBlock {
                        id,
                        block_type,
                        enabled,
                        values: coerced_values,
                    });
                }
            }

            if errors.is_empty() {
                Ok(FieldValue::Replicator(out))
            } else {
                Err(errors)
            }
        }

        other => Err(vec![type_error(
            field_path,
            "array of replicator blocks",
            &other,
        )]),
    }
}

fn coerce_aesop(
    raw: FieldValue,
    allowed_sets: Option<&IndexMap<String, IndexMap<String, FieldCoercionSpec>>>,
    allow_markdown_input: bool,
    field_path: &str,
    options: CoercionOptions,
) -> Result<FieldValue, Vec<CoercionError>> {
    match raw {
        FieldValue::String(md) if options.parse_markdown_aesop && allow_markdown_input => {
            Ok(FieldValue::Aesop(markdown_to_aesop_nodes(&md)))
        }

        FieldValue::Aesop(nodes) => {
            let mut out = Vec::with_capacity(nodes.len());
            let mut errors = Vec::new();

            for (idx, node) in nodes.into_iter().enumerate() {
                let item_path = format!("{field_path}[{idx}]");
                match node {
                    AesopNode::Prose { node } => {
                        validate_prose_json_node(&node, &item_path, &mut errors);
                        out.push(AesopNode::Prose { node });
                    }
                    AesopNode::Set {
                        id,
                        block_type,
                        enabled,
                        values,
                    } => {
                        let id = if id.trim().is_empty() {
                            if options.generate_missing_block_ids {
                                ulid::Ulid::generate().to_string()
                            } else {
                                errors.push(missing_block_id_error(&item_path));
                                id
                            }
                        } else {
                            id
                        };

                        if block_type.trim().is_empty() {
                            errors.push(type_error(
                                &format!("{item_path}.type"),
                                "non-empty string",
                                &FieldValue::String(block_type),
                            ));
                            continue;
                        }

                        let values_path = format!("{item_path}.values");
                        let coerced_values = match allowed_sets {
                            Some(allowed_map) => {
                                if let Some(child_specs) = allowed_map.get(&block_type) {
                                    let (vals, child_errs) = coerce_child_map(
                                        values,
                                        child_specs,
                                        &values_path,
                                        options,
                                    );
                                    errors.extend(child_errs);
                                    vals
                                } else {
                                    errors.push(unknown_block_type_error(
                                        &format!("{item_path}.type"),
                                        &block_type,
                                        allowed_map,
                                    ));
                                    values
                                }
                            }
                            None => values,
                        };

                        out.push(AesopNode::Set {
                            id,
                            block_type,
                            enabled,
                            values: coerced_values,
                        });
                    }
                }
            }

            if errors.is_empty() {
                Ok(FieldValue::Aesop(out))
            } else {
                Err(errors)
            }
        }

        FieldValue::List(items) => {
            let mut out = Vec::with_capacity(items.len());
            let mut errors = Vec::new();

            for (idx, item) in items.into_iter().enumerate() {
                let item_path = format!("{field_path}[{idx}]");
                let FieldValue::Map(mut map) = item else {
                    errors.push(type_error(&item_path, "object", &item));
                    continue;
                };

                let kind = match map.shift_remove("kind") {
                    Some(FieldValue::String(k)) => k,
                    Some(FieldValue::Null) | None => {
                        errors.push(required_error(
                            &format!("{item_path}.kind"),
                            "kind",
                            "string ('prose' or 'set')",
                        ));
                        continue;
                    }
                    Some(other) => {
                        errors.push(type_error(
                            &format!("{item_path}.kind"),
                            "string ('prose' or 'set')",
                            &other,
                        ));
                        continue;
                    }
                };

                match kind.as_str() {
                    "prose" => {
                        let node_entry = map.shift_remove("node");
                        for (extra_key, extra_val) in map {
                            let extra_path = join_field_path(&item_path, &extra_key);
                            errors.push(CoercionError {
                                field_path: extra_path.clone(),
                                rule: "unknown_field".to_owned(),
                                expected: "Only allowed Aesop prose envelope keys: [kind, node]"
                                    .to_owned(),
                                actual: summarize_field_value(&extra_val),
                                message: format!(
                                    "Field '{extra_path}' failed rule 'unknown_field': unexpected key '{extra_key}' in Aesop prose node envelope."
                                ),
                                fix_hint: format!(
                                    "Remove unknown key '{extra_key}' from the Aesop prose node envelope."
                                ),
                            });
                        }

                        match node_entry {
                            Some(FieldValue::Map(node_map)) => {
                                let node_field_val = FieldValue::Map(node_map);
                                match node_field_val.to_json_value() {
                                    Ok(node_json) => {
                                        let err_count_before = errors.len();
                                        validate_prose_json_node(
                                            &node_json,
                                            &item_path,
                                            &mut errors,
                                        );
                                        if errors.len() == err_count_before {
                                            out.push(AesopNode::Prose { node: node_json });
                                        }
                                    }
                                    Err(err) => {
                                        errors.push(CoercionError {
                                            field_path: format!("{item_path}.node"),
                                            rule: "type".to_owned(),
                                            expected: "valid ProseMirror JSON object".to_owned(),
                                            actual: summarize_field_value(&node_field_val),
                                            message: format!(
                                                "Field '{item_path}.node' failed conversion: {err}."
                                            ),
                                            fix_hint: "Ensure all numeric values inside 'node' are finite.".to_owned(),
                                        });
                                    }
                                }
                            }
                            Some(FieldValue::Null) | None => {
                                errors.push(required_error(
                                    &format!("{item_path}.node"),
                                    "node",
                                    "object",
                                ));
                            }
                            Some(other) => {
                                errors.push(type_error(
                                    &format!("{item_path}.node"),
                                    "object",
                                    &other,
                                ));
                            }
                        }
                    }

                    "set" => {
                        let block_type = match map.shift_remove("type") {
                            Some(FieldValue::String(s)) if !s.trim().is_empty() => Some(s),
                            Some(FieldValue::Null) | None => {
                                errors.push(required_error(
                                    &format!("{item_path}.type"),
                                    "type",
                                    "string",
                                ));
                                None
                            }
                            Some(other) => {
                                errors.push(type_error(
                                    &format!("{item_path}.type"),
                                    "non-empty string",
                                    &other,
                                ));
                                None
                            }
                        };

                        let id = match map.shift_remove("id") {
                            Some(FieldValue::String(s)) if !s.trim().is_empty() => Some(s),
                            Some(FieldValue::String(_)) | Some(FieldValue::Null) | None => {
                                if options.generate_missing_block_ids {
                                    Some(ulid::Ulid::generate().to_string())
                                } else {
                                    errors.push(missing_block_id_error(&item_path));
                                    None
                                }
                            }
                            Some(other) => {
                                errors.push(type_error(
                                    &format!("{item_path}.id"),
                                    "non-empty string",
                                    &other,
                                ));
                                None
                            }
                        };

                        let enabled = match map.shift_remove("enabled") {
                            None => Some(true),
                            Some(FieldValue::Bool(b)) => Some(b),
                            Some(other) => {
                                errors.push(type_error(
                                    &format!("{item_path}.enabled"),
                                    "boolean",
                                    &other,
                                ));
                                None
                            }
                        };

                        let raw_values = match map.shift_remove("values") {
                            Some(FieldValue::Map(vals)) => Some(vals),
                            Some(FieldValue::Null) | None => {
                                errors.push(required_error(
                                    &format!("{item_path}.values"),
                                    "values",
                                    "object",
                                ));
                                None
                            }
                            Some(other) => {
                                errors.push(type_error(
                                    &format!("{item_path}.values"),
                                    "object",
                                    &other,
                                ));
                                None
                            }
                        };

                        for (extra_key, extra_val) in map {
                            let extra_path = join_field_path(&item_path, &extra_key);
                            errors.push(CoercionError {
                                field_path: extra_path.clone(),
                                rule: "unknown_field".to_owned(),
                                expected: "Only allowed Aesop set envelope keys: [kind, id, type, enabled, values]"
                                    .to_owned(),
                                actual: summarize_field_value(&extra_val),
                                message: format!(
                                    "Field '{extra_path}' failed rule 'unknown_field': unexpected key '{extra_key}' in Aesop set envelope."
                                ),
                                fix_hint: format!(
                                    "Remove unknown key '{extra_key}' from the Aesop set envelope or move block fields inside 'values'."
                                ),
                            });
                        }

                        let coerced_values = match (&block_type, raw_values, allowed_sets) {
                            (Some(bt), Some(vals), Some(allowed_map)) => {
                                if let Some(child_specs) = allowed_map.get(bt) {
                                    let values_path = format!("{item_path}.values");
                                    let (coerced, child_errs) =
                                        coerce_child_map(vals, child_specs, &values_path, options);
                                    errors.extend(child_errs);
                                    Some(coerced)
                                } else {
                                    errors.push(unknown_block_type_error(
                                        &format!("{item_path}.type"),
                                        bt,
                                        allowed_map,
                                    ));
                                    Some(vals)
                                }
                            }
                            (Some(bt), None, Some(allowed_map)) => {
                                if !allowed_map.contains_key(bt) {
                                    errors.push(unknown_block_type_error(
                                        &format!("{item_path}.type"),
                                        bt,
                                        allowed_map,
                                    ));
                                }
                                None
                            }
                            (_, vals, _) => vals,
                        };

                        if let (Some(id), Some(block_type), Some(enabled), Some(values)) =
                            (id, block_type, enabled, coerced_values)
                        {
                            out.push(AesopNode::Set {
                                id,
                                block_type,
                                enabled,
                                values,
                            });
                        }
                    }

                    other => {
                        let actual = truncate_summary(other);
                        errors.push(CoercionError {
                            field_path: format!("{item_path}.kind"),
                            rule: "enum".to_owned(),
                            expected: "One of: [prose, set]".to_owned(),
                            actual: actual.clone(),
                            message: format!(
                                "Field '{item_path}.kind' failed rule 'enum': expected 'prose' or 'set', got '{actual}'."
                            ),
                            fix_hint: format!(
                                "Replace '{actual}' with one of the allowed options: [prose, set]."
                            ),
                        });
                    }
                }
            }

            if errors.is_empty() {
                Ok(FieldValue::Aesop(out))
            } else {
                Err(errors)
            }
        }

        other => Err(vec![type_error(
            field_path,
            "array of aesop nodes",
            &other,
        )]),
    }
}

fn validate_prose_json_node(node: &Value, item_path: &str, errors: &mut Vec<CoercionError>) {
    let Some(obj) = node.as_object() else {
        errors.push(CoercionError {
            field_path: format!("{item_path}.node"),
            rule: "type".to_owned(),
            expected: "object".to_owned(),
            actual: summarize_json_value(node),
            message: format!(
                "Field '{item_path}.node' failed rule 'type': expected object, got {}.",
                json_type_name(node)
            ),
            fix_hint: format!(
                "Change '{item_path}.node' from {} to object.",
                json_type_name(node)
            ),
        });
        return;
    };

    match obj.get("type") {
        Some(Value::String(s)) if !s.trim().is_empty() => {}
        Some(Value::Null) | None => {
            errors.push(required_error(
                &format!("{item_path}.node.type"),
                "type",
                "string",
            ));
        }
        Some(other) => {
            errors.push(CoercionError {
                field_path: format!("{item_path}.node.type"),
                rule: "type".to_owned(),
                expected: "non-empty string".to_owned(),
                actual: summarize_json_value(other),
                message: format!(
                    "Field '{item_path}.node.type' failed rule 'type': expected non-empty string, got {}.",
                    json_type_name(other)
                ),
                fix_hint: format!(
                    "Change '{item_path}.node.type' from {} to non-empty string.",
                    json_type_name(other)
                ),
            });
        }
    }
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

fn join_field_path(prefix: &str, key: &str) -> String {
    let needs_escape = key.is_empty()
        || key
            .chars()
            .any(|c| c == '.' || c == '[' || c == ']' || c.is_whitespace());

    if needs_escape {
        let escaped = key.replace('\\', "\\\\").replace('"', "\\\"");
        if prefix.is_empty() {
            format!("[\"{escaped}\"]")
        } else {
            format!("{prefix}[\"{escaped}\"]")
        }
    } else if prefix.is_empty() {
        key.to_owned()
    } else {
        format!("{prefix}.{key}")
    }
}

fn type_error(field_path: &str, expected: &str, actual: &FieldValue) -> CoercionError {
    let actual_type = actual.type_name();
    let actual_summary = summarize_field_value(actual);
    CoercionError {
        field_path: field_path.to_owned(),
        rule: "type".to_owned(),
        expected: expected.to_owned(),
        actual: actual_summary,
        message: format!(
            "Field '{field_path}' failed rule 'type': expected {expected}, got {actual_type}."
        ),
        fix_hint: format!("Change '{field_path}' from {actual_type} to {expected}."),
    }
}

fn required_error(field_path: &str, handle: &str, expected_type: &str) -> CoercionError {
    CoercionError {
        field_path: field_path.to_owned(),
        rule: "required".to_owned(),
        expected: format!("Non-empty {expected_type} value"),
        actual: "null".to_owned(),
        message: format!(
            "Field '{field_path}' failed rule 'required': expected non-empty {expected_type} value."
        ),
        fix_hint: format!(
            "Provide a value for '{handle}' (or omit only if its show_when condition is false)."
        ),
    }
}

fn missing_block_id_error(item_path: &str) -> CoercionError {
    let id_path = format!("{item_path}.id");
    CoercionError {
        field_path: id_path.clone(),
        rule: "required".to_owned(),
        expected: "Non-empty string block id (ULID)".to_owned(),
        actual: "null".to_owned(),
        message: format!(
            "Field '{id_path}' failed rule 'required': block is missing a non-empty 'id'."
        ),
        fix_hint: "Provide a unique block 'id' (ULID) or enable automatic block ID generation."
            .to_owned(),
    }
}

fn unknown_block_type_error(
    type_path: &str,
    actual_type: &str,
    allowed_map: &IndexMap<String, IndexMap<String, FieldCoercionSpec>>,
) -> CoercionError {
    let allowed_csv: String = allowed_map
        .keys()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    let actual = truncate_summary(actual_type);
    CoercionError {
        field_path: type_path.to_owned(),
        rule: "unknown_block_type".to_owned(),
        expected: format!("One of allowed blocks: [{allowed_csv}]"),
        actual: actual.clone(),
        message: format!(
            "Field '{type_path}' failed rule 'unknown_block_type': expected one of [{allowed_csv}], got '{actual}'."
        ),
        fix_hint: format!(
            "Set 'type' to an allowed block handle ([{allowed_csv}]) or register a new block in blocks/."
        ),
    }
}

fn summarize_field_value(value: &FieldValue) -> String {
    match value {
        FieldValue::Null => "null".to_owned(),
        FieldValue::Bool(b) => b.to_string(),
        FieldValue::Integer(n) => n.to_string(),
        FieldValue::Float(f) => f.to_string(),
        FieldValue::Date(d) => d.format("%Y-%m-%d").to_string(),
        FieldValue::DateTime(dt) => dt.to_rfc3339_opts(SecondsFormat::AutoSi, true),
        FieldValue::String(s) => truncate_summary(s),
        FieldValue::Aesop(nodes) => format!("<aesop with {} node(s)>", nodes.len()),
        FieldValue::Replicator(blocks) => format!("<replicator with {} block(s)>", blocks.len()),
        FieldValue::List(items) => format!("<array with {} item(s)>", items.len()),
        FieldValue::Map(map) => format!("<object with {} key(s)>", map.len()),
    }
}

fn summarize_json_value(value: &Value) -> String {
    match value {
        Value::Null => "null".to_owned(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => truncate_summary(s),
        Value::Array(items) => format!("<array with {} item(s)>", items.len()),
        Value::Object(map) => format!("<object with {} key(s)>", map.len()),
    }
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

fn truncate_summary(input: &str) -> String {
    let count = input.chars().count();
    if count <= MAX_ACTUAL_SUMMARY_CHARS {
        input.to_owned()
    } else {
        let mut truncated: String = input.chars().take(MAX_ACTUAL_SUMMARY_CHARS - 3).collect();
        truncated.push_str("...");
        truncated
    }
}

fn is_prosemirror_block_type(node_type: &str) -> bool {
    matches!(
        node_type,
        "doc"
            | "paragraph"
            | "heading"
            | "blockquote"
            | "listItem"
            | "bulletList"
            | "orderedList"
            | "taskList"
            | "taskItem"
            | "codeBlock"
            | "table"
            | "tableRow"
            | "tableCell"
            | "tableHeader"
            | "horizontalRule"
    )
}

/// Extracts normalized plain text directly from a borrowed [`AesopNode`] slice without cloning
/// the underlying ProseMirror JSON trees or block values.
#[must_use]
pub fn aesop_nodes_plain_text(nodes: &[AesopNode]) -> String {
    let mut parts = Vec::new();
    collect_aesop_nodes_plain_text(nodes, &mut parts);
    if parts.is_empty() {
        return String::new();
    }
    normalize_plain_text(&parts.join(" "))
}

fn collect_aesop_nodes_plain_text(nodes: &[AesopNode], parts: &mut Vec<String>) {
    for node in nodes {
        match node {
            AesopNode::Prose { node } => {
                let mut prose_buf = String::new();
                extract_prosemirror_text(node, &mut prose_buf, 0);
                if !prose_buf.trim().is_empty() {
                    parts.push(prose_buf);
                }
            }
            AesopNode::Set {
                enabled, values, ..
            } => {
                if *enabled {
                    for val in values.values() {
                        val.collect_plain_text(parts);
                    }
                }
            }
        }
    }
}

fn extract_prosemirror_text(node: &Value, out: &mut String, depth: usize) {
    if depth >= MAX_PROSEMIRROR_DEPTH {
        return;
    }
    let Some(obj) = node.as_object() else {
        return;
    };

    let node_type = obj.get("type").and_then(Value::as_str).unwrap_or("");
    let is_block = is_prosemirror_block_type(node_type);

    if is_block && !out.is_empty() && !out.ends_with(' ') {
        out.push(' ');
    }

    match node_type {
        "hardBreak" => out.push(' '),
        "image" => {
            if let Some(alt) = obj
                .get("attrs")
                .and_then(|attrs| attrs.get("alt"))
                .and_then(Value::as_str)
                && !alt.is_empty()
            {
                if !out.is_empty() && !out.ends_with(char::is_whitespace) {
                    out.push(' ');
                }
                out.push_str(alt);
                out.push(' ');
            }
        }
        _ => {
            if let Some(text) = obj.get("text").and_then(Value::as_str) {
                out.push_str(text);
            }
            if let Some(children) = obj.get("content").and_then(Value::as_array) {
                for child in children {
                    extract_prosemirror_text(child, out, depth + 1);
                }
            }
        }
    }

    if is_block && !out.is_empty() && !out.ends_with(' ') {
        out.push(' ');
    }
}

fn normalize_plain_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_ws = true;
    for ch in raw.chars() {
        if ch.is_whitespace() {
            if !in_ws {
                out.push(' ');
                in_ws = true;
            }
        } else {
            out.push(ch);
            in_ws = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn prosemirror_text_node(text: String) -> Value {
    let mut obj = serde_json::Map::with_capacity(2);
    obj.insert("type".to_owned(), Value::String("text".to_owned()));
    obj.insert("text".to_owned(), Value::String(text));
    Value::Object(obj)
}

fn strip_up_to_three_leading_spaces(line: &str) -> Option<&str> {
    let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
    if leading_spaces <= 3 {
        Some(&line[leading_spaces..])
    } else {
        None
    }
}

fn parse_code_fence_open(line: &str) -> Option<(usize, String)> {
    let rest = strip_up_to_three_leading_spaces(line)?;
    let tick_count = rest.bytes().take_while(|&b| b == b'`').count();
    if tick_count < 3 {
        return None;
    }
    let info = rest[tick_count..].trim();
    if info.contains('`') {
        return None;
    }
    let language = info
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_owned();
    Some((tick_count, language))
}

fn is_code_fence_close(line: &str, open_len: usize) -> bool {
    let Some(rest) = strip_up_to_three_leading_spaces(line) else {
        return false;
    };
    let trimmed = rest.trim_end();
    trimmed.len() >= open_len && trimmed.bytes().all(|b| b == b'`')
}

fn parse_atx_heading(line: &str) -> Option<(u8, String)> {
    let rest = strip_up_to_three_leading_spaces(line)?;
    let hash_count = rest.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hash_count) {
        return None;
    }
    let after_hashes = &rest[hash_count..];
    if !after_hashes.is_empty()
        && !after_hashes.starts_with(' ')
        && !after_hashes.starts_with('\t')
    {
        return None;
    }
    let trimmed = after_hashes.trim();
    let without_closing = trimmed.trim_end_matches('#');
    let text = if without_closing.len() < trimmed.len()
        && (without_closing.is_empty()
            || without_closing.ends_with(' ')
            || without_closing.ends_with('\t'))
    {
        without_closing.trim()
    } else {
        trimmed
    };
    #[allow(clippy::cast_possible_truncation)]
    Some((hash_count as u8, text.to_owned()))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::codec::frontmatter::{frontmatter_parse_options, frontmatter_serializer_options};

    fn fixture_d_json() -> Value {
        json!({
            "version_label": "2026-12-01",
            "publish_date": "2026-12-01",
            "published_at_text": "2026-12-01T14:30:00Z",
            "event_start": "2026-12-01T14:30:00Z",
            "postal_code": "02138",
            "empty_tags": [],
            "empty_blocks": [],
            "empty_aesop": [],
            "content": [
                {
                    "kind": "prose",
                    "node": {
                        "type": "doc",
                        "content": [
                            {
                                "type": "heading",
                                "attrs": { "level": 2 },
                                "content": [{ "type": "text", "text": "Hello Stoke" }]
                            },
                            {
                                "type": "paragraph",
                                "content": [
                                    { "type": "text", "text": "Fast " },
                                    { "type": "text", "marks": [{ "type": "bold" }], "text": "flat-file" },
                                    { "type": "text", "text": " CMS." }
                                ]
                            }
                        ]
                    }
                },
                {
                    "kind": "set",
                    "id": "01J00000000000000000000001",
                    "type": "callout",
                    "enabled": true,
                    "values": { "tone": "tip", "body": "Enabled callout text." }
                },
                {
                    "kind": "set",
                    "id": "01J00000000000000000000002",
                    "type": "callout",
                    "enabled": false,
                    "values": { "tone": "warning", "body": "DISABLED MUST NOT APPEAR" }
                }
            ],
            "blocks": [
                {
                    "id": "01J00000000000000000000003",
                    "type": "hero",
                    "enabled": true,
                    "headline": "Build in Rust",
                    "cta_label": "Get Started",
                    "cta_url": "/docs"
                },
                {
                    "id": "01J00000000000000000000004",
                    "type": "hero",
                    "enabled": false,
                    "headline": "HIDDEN BLOCK MUST NOT APPEAR"
                }
            ]
        })
    }

    fn fixture_d_specs() -> IndexMap<String, FieldCoercionSpec> {
        let mut callout_fields = IndexMap::new();
        callout_fields.insert("tone".into(), FieldCoercionSpec::String);
        callout_fields.insert("body".into(), FieldCoercionSpec::String);

        let mut hero_fields = IndexMap::new();
        hero_fields.insert("headline".into(), FieldCoercionSpec::String);
        hero_fields.insert("cta_label".into(), FieldCoercionSpec::String);
        hero_fields.insert("cta_url".into(), FieldCoercionSpec::String);

        let mut aesop_sets = IndexMap::new();
        aesop_sets.insert("callout".into(), callout_fields);

        let mut replicator_blocks = IndexMap::new();
        replicator_blocks.insert("hero".into(), hero_fields);

        let mut specs = IndexMap::new();
        specs.insert("version_label".into(), FieldCoercionSpec::String);
        specs.insert("publish_date".into(), FieldCoercionSpec::Date);
        specs.insert("published_at_text".into(), FieldCoercionSpec::String);
        specs.insert("event_start".into(), FieldCoercionSpec::DateTime);
        specs.insert("postal_code".into(), FieldCoercionSpec::String);
        specs.insert("empty_tags".into(), FieldCoercionSpec::StringList);
        specs.insert(
            "empty_blocks".into(),
            FieldCoercionSpec::Replicator {
                allowed_blocks: Some(replicator_blocks.clone()),
            },
        );
        specs.insert(
            "empty_aesop".into(),
            FieldCoercionSpec::Aesop {
                allowed_sets: Some(aesop_sets.clone()),
                allow_markdown_input: true,
            },
        );
        specs.insert(
            "content".into(),
            FieldCoercionSpec::Aesop {
                allowed_sets: Some(aesop_sets),
                allow_markdown_input: true,
            },
        );
        specs.insert(
            "blocks".into(),
            FieldCoercionSpec::Replicator {
                allowed_blocks: Some(replicator_blocks),
            },
        );
        specs
    }

    #[test]
    fn fixture_d_tier1_vs_tier2_and_plain_text() {
        let json_doc = fixture_d_json();

        // Tier-1 assertions: zero heuristic guessing.
        let tier1 = FieldValue::from_json_value(&json_doc).unwrap();
        let FieldValue::Map(tier1_map) = &tier1 else {
            panic!("expected root map");
        };
        assert_eq!(
            tier1_map.get("version_label"),
            Some(&FieldValue::String("2026-12-01".into()))
        );
        assert_eq!(
            tier1_map.get("publish_date"),
            Some(&FieldValue::String("2026-12-01".into()))
        );
        assert_eq!(
            tier1_map.get("published_at_text"),
            Some(&FieldValue::String("2026-12-01T14:30:00Z".into()))
        );
        assert_eq!(
            tier1_map.get("event_start"),
            Some(&FieldValue::String("2026-12-01T14:30:00Z".into()))
        );
        assert_eq!(
            tier1_map.get("postal_code"),
            Some(&FieldValue::String("02138".into()))
        );
        assert_eq!(tier1_map.get("empty_tags"), Some(&FieldValue::List(vec![])));
        assert_eq!(
            tier1_map.get("empty_blocks"),
            Some(&FieldValue::List(vec![]))
        );
        assert_eq!(tier1_map.get("empty_aesop"), Some(&FieldValue::List(vec![])));

        // Tier-2 assertions via coerce_map_with_specs.
        let raw_map: IndexMap<String, Value> = json_doc
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let (coerced, errors) =
            coerce_map_with_specs(raw_map, &fixture_d_specs(), "data", CoercionOptions::default());
        assert!(errors.is_empty(), "unexpected coercion errors: {errors:?}");

        assert_eq!(
            coerced.get("version_label"),
            Some(&FieldValue::String("2026-12-01".into()))
        );
        assert_eq!(
            coerced.get("publish_date"),
            Some(&FieldValue::Date(
                NaiveDate::from_ymd_opt(2026, 12, 1).unwrap()
            ))
        );
        assert_eq!(
            coerced.get("published_at_text"),
            Some(&FieldValue::String("2026-12-01T14:30:00Z".into()))
        );
        let expected_dt = DateTime::parse_from_rfc3339("2026-12-01T14:30:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(
            coerced.get("event_start"),
            Some(&FieldValue::DateTime(expected_dt))
        );
        assert_eq!(
            coerced.get("postal_code"),
            Some(&FieldValue::String("02138".into()))
        );
        assert_eq!(coerced.get("empty_tags"), Some(&FieldValue::List(vec![])));
        assert_eq!(
            coerced.get("empty_blocks"),
            Some(&FieldValue::Replicator(vec![]))
        );
        assert_eq!(coerced.get("empty_aesop"), Some(&FieldValue::Aesop(vec![])));

        // Exact plain-text assertions from R1.1 Fixture D.
        let content = coerced.get("content").unwrap();
        assert!(matches!(content, FieldValue::Aesop(_)));
        assert_eq!(
            content.as_plain_text(),
            "Hello Stoke Fast flat-file CMS. tip Enabled callout text."
        );

        let blocks = coerced.get("blocks").unwrap();
        assert!(matches!(blocks, FieldValue::Replicator(_)));
        assert_eq!(blocks.as_plain_text(), "Build in Rust Get Started /docs");
    }

    #[test]
    fn yaml11_traps_and_numeric_strings_stay_strings() {
        let yaml = "\
country_code: NO
flag_yes: yes
flag_no: no
power_on: on
power_off: off
postal_code: 02138
sku: 1_000
quoted_number: \"42\"
actual_bool: true
actual_int: 1
actual_float: 1.5
";
        let parsed: IndexMap<String, FieldValue> =
            serde_saphyr::from_str_with_options(yaml, frontmatter_parse_options()).unwrap();

        assert_eq!(
            parsed.get("country_code"),
            Some(&FieldValue::String("NO".into()))
        );
        assert_eq!(
            parsed.get("flag_yes"),
            Some(&FieldValue::String("yes".into()))
        );
        assert_eq!(parsed.get("flag_no"), Some(&FieldValue::String("no".into())));
        assert_eq!(
            parsed.get("power_on"),
            Some(&FieldValue::String("on".into()))
        );
        assert_eq!(
            parsed.get("power_off"),
            Some(&FieldValue::String("off".into()))
        );
        assert_eq!(
            parsed.get("postal_code"),
            Some(&FieldValue::String("02138".into()))
        );
        assert_eq!(parsed.get("sku"), Some(&FieldValue::String("1_000".into())));
        assert_eq!(
            parsed.get("quoted_number"),
            Some(&FieldValue::String("42".into()))
        );
        assert_eq!(parsed.get("actual_bool"), Some(&FieldValue::Bool(true)));
        assert_eq!(parsed.get("actual_int"), Some(&FieldValue::Integer(1)));
        assert_eq!(parsed.get("actual_float"), Some(&FieldValue::Float(1.5)));
    }

    #[test]
    fn lossless_json_and_yaml_round_trip_preserves_order_and_types() {
        let mut inner = IndexMap::new();
        inner.insert("zeta".into(), FieldValue::Integer(1));
        inner.insert("alpha".into(), FieldValue::Float(1.5));
        inner.insert("empty".into(), FieldValue::List(vec![]));
        inner.insert("nil".into(), FieldValue::Null);
        inner.insert("flag".into(), FieldValue::Bool(false));
        inner.insert(
            "date_like_text".into(),
            FieldValue::String("2026-12-01".into()),
        );
        let root = FieldValue::Map(inner);

        // JSON bijection.
        let as_json = root.to_json_value().unwrap();
        assert_eq!(as_json["zeta"], json!(1));
        assert!(as_json["zeta"].is_i64());
        let from_json = FieldValue::from_json_value(&as_json).unwrap();
        assert_eq!(from_json, root);

        // Serde JSON string round-trip.
        let json_str = serde_json::to_string(&root).unwrap();
        let from_str: FieldValue = serde_json::from_str(&json_str).unwrap();
        assert_eq!(from_str, root);

        // YAML round-trip preserving key order and integer vs float distinction.
        let yaml_str =
            serde_saphyr::to_string_with_options(&root, frontmatter_serializer_options()).unwrap();
        let from_yaml: FieldValue =
            serde_saphyr::from_str_with_options(&yaml_str, frontmatter_parse_options()).unwrap();
        assert_eq!(from_yaml, root);
        let FieldValue::Map(yaml_map) = from_yaml else {
            panic!("expected map");
        };
        let keys: Vec<&str> = yaml_map.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            vec!["zeta", "alpha", "empty", "nil", "flag", "date_like_text"]
        );

        // Typed Date and DateTime serialize cleanly to natural strings.
        let date_val = FieldValue::Date(NaiveDate::from_ymd_opt(2026, 12, 1).unwrap());
        assert_eq!(date_val.to_json_value().unwrap(), json!("2026-12-01"));
        assert_eq!(serde_json::to_value(&date_val).unwrap(), json!("2026-12-01"));

        let dt_val = FieldValue::DateTime(
            DateTime::parse_from_rfc3339("2026-12-01T14:30:00+02:00")
                .unwrap()
                .with_timezone(&Utc),
        );
        assert_eq!(
            dt_val.to_json_value().unwrap(),
            json!("2026-12-01T12:30:00Z")
        );
        assert_eq!(
            serde_json::to_value(&dt_val).unwrap(),
            json!("2026-12-01T12:30:00Z")
        );
    }

    #[test]
    fn rejects_non_finite_floats_and_strict_type_mismatches() {
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let fv = FieldValue::Float(bad);
            assert_eq!(fv.to_json_value(), Err(FieldValueError::NonFiniteFloat));
            assert!(serde_json::to_string(&fv).is_err());
            let err = coerce_value_with_spec(
                fv,
                &FieldCoercionSpec::Number,
                "data.score",
                CoercionOptions::default(),
            )
            .unwrap_err();
            assert_eq!(err[0].field_path, "data.score");
            assert_eq!(err[0].rule, "type");
        }

        // Fractional float rejected by Integer spec; exact integral float accepted.
        assert!(
            coerce_value_with_spec(
                FieldValue::Float(3.5),
                &FieldCoercionSpec::Integer,
                "data.count",
                CoercionOptions::default()
            )
            .is_err()
        );
        assert_eq!(
            coerce_value_with_spec(
                FieldValue::Float(42.0),
                &FieldCoercionSpec::Integer,
                "data.count",
                CoercionOptions::default()
            ),
            Ok(FieldValue::Integer(42))
        );

        // Numeric strings rejected for Integer and Number; "true" rejected for Bool.
        assert!(
            coerce_value_with_spec(
                FieldValue::String("42".into()),
                &FieldCoercionSpec::Integer,
                "data.count",
                CoercionOptions::default()
            )
            .is_err()
        );
        assert!(
            coerce_value_with_spec(
                FieldValue::String("42".into()),
                &FieldCoercionSpec::Number,
                "data.price",
                CoercionOptions::default()
            )
            .is_err()
        );
        assert!(
            coerce_value_with_spec(
                FieldValue::String("true".into()),
                &FieldCoercionSpec::Bool,
                "data.featured",
                CoercionOptions::default()
            )
            .is_err()
        );
        assert!(
            coerce_value_with_spec(
                FieldValue::Integer(42),
                &FieldCoercionSpec::String,
                "data.title",
                CoercionOptions::default()
            )
            .is_err()
        );

        // Invalid dates & datetimes rejected with date_format rule.
        for bad_date in ["2026-02-30", "not-a-date", "2026-1-5", "2026-12-01T00:00:00Z"] {
            let errs = coerce_value_with_spec(
                FieldValue::String(bad_date.into()),
                &FieldCoercionSpec::Date,
                "data.publish_date",
                CoercionOptions::default(),
            )
            .unwrap_err();
            assert_eq!(errs[0].rule, "date_format");
            assert_eq!(errs[0].field_path, "data.publish_date");
        }
        let dt_errs = coerce_value_with_spec(
            FieldValue::String("2026-12-01".into()),
            &FieldCoercionSpec::DateTime,
            "data.event_start",
            CoercionOptions::default(),
        )
        .unwrap_err();
        assert_eq!(dt_errs[0].rule, "date_format");

        // Null passes through on every spec.
        let all_specs = [
            FieldCoercionSpec::String,
            FieldCoercionSpec::Bool,
            FieldCoercionSpec::Integer,
            FieldCoercionSpec::Number,
            FieldCoercionSpec::Date,
            FieldCoercionSpec::DateTime,
            FieldCoercionSpec::StringList,
            FieldCoercionSpec::Link,
            FieldCoercionSpec::Group(IndexMap::new()),
            FieldCoercionSpec::Replicator {
                allowed_blocks: None,
            },
            FieldCoercionSpec::Aesop {
                allowed_sets: None,
                allow_markdown_input: true,
            },
        ];
        for spec in &all_specs {
            assert_eq!(
                coerce_value_with_spec(
                    FieldValue::Null,
                    spec,
                    "data.field",
                    CoercionOptions::default()
                ),
                Ok(FieldValue::Null)
            );
        }
    }

    #[test]
    fn nested_replicator_group_unknown_block_and_auto_ulid() {
        let mut inner_card = IndexMap::new();
        inner_card.insert("title".into(), FieldCoercionSpec::String);
        inner_card.insert("published".into(), FieldCoercionSpec::Date);

        let mut inner_blocks = IndexMap::new();
        inner_blocks.insert("card".into(), inner_card);

        let mut section_fields = IndexMap::new();
        section_fields.insert("heading".into(), FieldCoercionSpec::String);
        section_fields.insert(
            "items".into(),
            FieldCoercionSpec::Replicator {
                allowed_blocks: Some(inner_blocks),
            },
        );
        let mut meta_group = IndexMap::new();
        meta_group.insert("weight".into(), FieldCoercionSpec::Integer);
        section_fields.insert("meta".into(), FieldCoercionSpec::Group(meta_group));

        let mut outer_blocks = IndexMap::new();
        outer_blocks.insert("section".into(), section_fields);

        let spec = FieldCoercionSpec::Replicator {
            allowed_blocks: Some(outer_blocks),
        };

        // Missing IDs fail when generate_missing_block_ids is false.
        let payload = json!([
            {
                "type": "section",
                "heading": "Features",
                "meta": { "weight": 10, "extra_preserved": "keep-me" },
                "items": [
                    {
                        "type": "card",
                        "title": "Fast",
                        "published": "2026-12-01"
                    }
                ]
            }
        ]);
        let errs = from_json_with_spec(&payload, &spec, "data.blocks", CoercionOptions::default())
            .unwrap_err();
        assert_eq!(errs.len(), 2);
        assert_eq!(errs[0].field_path, "data.blocks[0].id");
        assert_eq!(errs[1].field_path, "data.blocks[0].items[0].id");

        // Auto-ULID succeeds when generate_missing_block_ids is true, defaults enabled=true,
        // coerces nested Date & Group, and preserves unknown group keys.
        let coerced = from_json_with_spec(
            &payload,
            &spec,
            "data.blocks",
            CoercionOptions {
                generate_missing_block_ids: true,
                parse_markdown_aesop: false,
            },
        )
        .unwrap();
        let FieldValue::Replicator(blocks) = coerced else {
            panic!("expected replicator");
        };
        assert_eq!(blocks.len(), 1);
        assert!(!blocks[0].id.is_empty());
        assert!(ulid::Ulid::from_string(&blocks[0].id).is_ok());
        assert!(blocks[0].enabled);

        let FieldValue::Map(meta) = blocks[0].values.get("meta").unwrap() else {
            panic!("expected meta map");
        };
        assert_eq!(meta.get("weight"), Some(&FieldValue::Integer(10)));
        assert_eq!(
            meta.get("extra_preserved"),
            Some(&FieldValue::String("keep-me".into()))
        );

        let FieldValue::Replicator(nested) = blocks[0].values.get("items").unwrap() else {
            panic!("expected nested replicator");
        };
        assert!(ulid::Ulid::from_string(&nested[0].id).is_ok());
        assert_eq!(
            nested[0].values.get("published"),
            Some(&FieldValue::Date(
                NaiveDate::from_ymd_opt(2026, 12, 1).unwrap()
            ))
        );

        // Unknown block type reports exact canonical path `data.blocks[1].type`.
        let unknown_payload = json!([
            {
                "id": "01J00000000000000000000010",
                "type": "section",
                "heading": "OK"
            },
            {
                "id": "01J00000000000000000000011",
                "type": "mystery_block",
                "foo": "bar"
            }
        ]);
        let errs = from_json_with_spec(
            &unknown_payload,
            &spec,
            "data.blocks",
            CoercionOptions::default(),
        )
        .unwrap_err();
        assert_eq!(errs.len(), 1);
        assert_eq!(errs[0].field_path, "data.blocks[1].type");
        assert_eq!(errs[0].rule, "unknown_block_type");
        assert!(errs[0].expected.contains("section"));
    }

    #[test]
    fn aesop_prose_hard_break_image_alt_sets_and_markdown_input() {
        let mut figure_fields = IndexMap::new();
        figure_fields.insert("caption".into(), FieldCoercionSpec::String);
        figure_fields.insert("year".into(), FieldCoercionSpec::Integer);

        let mut allowed_sets = IndexMap::new();
        allowed_sets.insert("figure".into(), figure_fields);

        let spec = FieldCoercionSpec::Aesop {
            allowed_sets: Some(allowed_sets),
            allow_markdown_input: true,
        };

        // Nested error path inside Aesop Set values must use `data.content[1].values.year`.
        let bad_set_payload = json!([
            {
                "kind": "prose",
                "node": { "type": "paragraph", "content": [{ "type": "text", "text": "Intro" }] }
            },
            {
                "kind": "set",
                "id": "01J00000000000000000000020",
                "type": "figure",
                "values": { "caption": "Diagram", "year": "not-an-int" }
            }
        ]);
        let errs = from_json_with_spec(
            &bad_set_payload,
            &spec,
            "data.content",
            CoercionOptions::default(),
        )
        .unwrap_err();
        assert_eq!(errs.len(), 1);
        assert_eq!(errs[0].field_path, "data.content[1].values.year");
        assert_eq!(errs[0].rule, "type");

        // Prose with hardBreak, image attrs.alt, inline marks without extra spacing, and Link map.
        let rich_aesop = FieldValue::Aesop(vec![
            AesopNode::Prose {
                node: json!({
                    "type": "doc",
                    "content": [
                        {
                            "type": "paragraph",
                            "content": [
                                { "type": "text", "text": "Line 1" },
                                { "type": "hardBreak" },
                                { "type": "text", "text": "Line 2" }
                            ]
                        },
                        {
                            "type": "paragraph",
                            "content": [
                                { "type": "text", "text": "un" },
                                { "type": "text", "marks": [{ "type": "italic" }], "text": "believable" },
                                { "type": "image", "attrs": { "src": "/img.png", "alt": "Stoke Logo" } },
                                { "type": "text", "text": "CMS" }
                            ]
                        }
                    ]
                }),
            },
            AesopNode::Set {
                id: "01J00000000000000000000021".into(),
                block_type: "figure".into(),
                enabled: true,
                values: {
                    let mut m = IndexMap::new();
                    let mut link = IndexMap::new();
                    link.insert("kind".into(), FieldValue::String("url".into()));
                    link.insert(
                        "url".into(),
                        FieldValue::String("https://stoke.rs".into()),
                    );
                    link.insert("label".into(), FieldValue::String("Homepage".into()));
                    link.insert("new_tab".into(), FieldValue::Bool(true));
                    m.insert("link".into(), FieldValue::Map(link));
                    m
                },
            },
        ]);
        assert_eq!(
            rich_aesop.as_plain_text(),
            "Line 1 Line 2 unbelievable Stoke Logo CMS https://stoke.rs Homepage"
        );

        // Plain Markdown convenience conversion when enabled.
        let md = "# Welcome to Stoke ##\n\nFirst line\nsecond line.\n\n```rust\nfn main() {}\n```\n\n## Details\n\n#not-a-heading\n";
        let coerced_md = coerce_value_with_spec(
            FieldValue::String(md.into()),
            &spec,
            "data.content",
            CoercionOptions {
                generate_missing_block_ids: false,
                parse_markdown_aesop: true,
            },
        )
        .unwrap();

        let FieldValue::Aesop(nodes) = &coerced_md else {
            panic!("expected aesop");
        };
        assert_eq!(nodes.len(), 5);
        assert_eq!(
            coerced_md.as_plain_text(),
            "Welcome to Stoke First line second line. fn main() {} Details #not-a-heading"
        );

        // Markdown string rejected when parse_markdown_aesop is false or allow_markdown_input is false.
        assert!(
            coerce_value_with_spec(
                FieldValue::String("# Title".into()),
                &spec,
                "data.content",
                CoercionOptions::default()
            )
            .is_err()
        );
        let no_md_spec = FieldCoercionSpec::Aesop {
            allowed_sets: None,
            allow_markdown_input: false,
        };
        assert!(
            coerce_value_with_spec(
                FieldValue::String("# Title".into()),
                &no_md_spec,
                "data.content",
                CoercionOptions {
                    generate_missing_block_ids: false,
                    parse_markdown_aesop: true,
                }
            )
            .is_err()
        );
    }

    #[test]
    fn truthiness_and_strict_json_comparisons() {
        // Truthiness table (R1.1 §1.2).
        assert!(!FieldValue::Null.is_truthy());
        assert!(!FieldValue::Bool(false).is_truthy());
        assert!(FieldValue::Bool(true).is_truthy());
        assert!(!FieldValue::Integer(0).is_truthy());
        assert!(FieldValue::Integer(-1).is_truthy());
        assert!(FieldValue::Integer(42).is_truthy());
        assert!(!FieldValue::Float(0.0).is_truthy());
        assert!(!FieldValue::Float(-0.0).is_truthy());
        assert!(!FieldValue::Float(f64::NAN).is_truthy());
        assert!(FieldValue::Float(0.5).is_truthy());
        assert!(FieldValue::Date(NaiveDate::from_ymd_opt(2026, 12, 1).unwrap()).is_truthy());
        assert!(FieldValue::DateTime(Utc::now()).is_truthy());
        assert!(!FieldValue::String(String::new()).is_truthy());
        assert!(FieldValue::String("0".into()).is_truthy());
        assert!(FieldValue::String("false".into()).is_truthy());
        assert!(!FieldValue::Aesop(vec![]).is_truthy());
        assert!(!FieldValue::Replicator(vec![]).is_truthy());
        assert!(!FieldValue::List(vec![]).is_truthy());
        assert!(!FieldValue::Map(IndexMap::new()).is_truthy());
        assert!(FieldValue::List(vec![FieldValue::Null]).is_truthy());

        // Strict comparisons (R1.1 §1.2).
        assert!(FieldValue::Null.matches_json_value(&json!(null)));
        assert!(!FieldValue::Null.matches_json_value(&json!(false)));
        assert!(FieldValue::Bool(true).matches_json_value(&json!(true)));
        assert!(!FieldValue::Bool(true).matches_json_value(&json!("true")));
        assert!(!FieldValue::Bool(true).matches_json_value(&json!(1)));

        // Integer vs integer & exact integral float within 2^53.
        assert!(FieldValue::Integer(42).matches_json_value(&json!(42)));
        assert!(FieldValue::Integer(42).matches_json_value(&json!(42.0)));
        assert!(!FieldValue::Integer(42).matches_json_value(&json!(42.5)));
        assert!(!FieldValue::Integer(42).matches_json_value(&json!("42")));
        assert!(!FieldValue::Integer(i64::MIN).matches_json_value(&json!(0.0)));
        assert!(!FieldValue::Integer((1i64 << 53) + 1).matches_json_value(&json!(9_007_199_254_740_992.0)));

        // Float comparisons.
        assert!(FieldValue::Float(3.5).matches_json_value(&json!(3.5)));
        assert!(FieldValue::Float(42.0).matches_json_value(&json!(42)));
        assert!(!FieldValue::Float(f64::NAN).matches_json_value(&json!(0.0)));

        // Date & DateTime comparisons (Z vs +00:00 and offset normalization).
        let date = FieldValue::Date(NaiveDate::from_ymd_opt(2026, 12, 1).unwrap());
        assert!(date.matches_json_value(&json!("2026-12-01")));
        assert!(!date.matches_json_value(&json!("2026-12-02")));
        assert!(!date.matches_json_value(&json!("2026-1-1")));

        let dt = FieldValue::DateTime(
            DateTime::parse_from_rfc3339("2026-12-01T14:30:00Z")
                .unwrap()
                .with_timezone(&Utc),
        );
        assert!(dt.matches_json_value(&json!("2026-12-01T14:30:00Z")));
        assert!(dt.matches_json_value(&json!("2026-12-01T14:30:00+00:00")));
        assert!(dt.matches_json_value(&json!("2026-12-01T16:30:00+02:00")));
        assert!(!dt.matches_json_value(&json!("2026-12-01T14:31:00Z")));

        // Case-sensitive string comparison.
        assert!(FieldValue::String("Rust".into()).matches_json_value(&json!("Rust")));
        assert!(!FieldValue::String("Rust".into()).matches_json_value(&json!("rust")));

        // Container equality.
        let list = FieldValue::List(vec![
            FieldValue::String("rust".into()),
            FieldValue::Integer(2024),
        ]);
        assert!(list.matches_json_value(&json!(["rust", 2024])));
        assert!(!list.matches_json_value(&json!(["rust", "2024"])));
    }

    #[test]
    fn plain_text_covers_all_variants_whitespace_and_link_discriminators() {
        assert_eq!(FieldValue::Null.as_plain_text(), "");
        assert_eq!(FieldValue::Bool(true).as_plain_text(), "");
        assert_eq!(FieldValue::Bool(false).as_plain_text(), "");
        assert_eq!(FieldValue::Integer(-42).as_plain_text(), "-42");
        assert_eq!(FieldValue::Float(3.25).as_plain_text(), "3.25");
        assert_eq!(
            FieldValue::Date(NaiveDate::from_ymd_opt(2026, 12, 1).unwrap()).as_plain_text(),
            "2026-12-01"
        );
        let dt = DateTime::parse_from_rfc3339("2026-12-01T14:30:05.123Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(
            FieldValue::DateTime(dt).as_plain_text(),
            "2026-12-01T14:30:05Z"
        );
        assert_eq!(
            FieldValue::String("  Hello\t\n\u{00A0}  Stoke \r\n CMS  ".into()).as_plain_text(),
            "Hello Stoke CMS"
        );

        // Link maps skip structural `kind` for url/entry/email, but keep non-link `kind`.
        let mut email_link = IndexMap::new();
        email_link.insert("kind".into(), FieldValue::String("email".into()));
        email_link.insert("email".into(), FieldValue::String("hi@stoke.rs".into()));
        email_link.insert("label".into(), FieldValue::String("Contact".into()));
        assert_eq!(
            FieldValue::Map(email_link).as_plain_text(),
            "hi@stoke.rs Contact"
        );

        let mut custom_map = IndexMap::new();
        custom_map.insert("kind".into(), FieldValue::String("custom".into()));
        custom_map.insert("name".into(), FieldValue::String("Widget".into()));
        assert_eq!(FieldValue::Map(custom_map).as_plain_text(), "custom Widget");

        // List filters empty values and joins with single spaces.
        let list = FieldValue::List(vec![
            FieldValue::Null,
            FieldValue::Bool(true),
            FieldValue::String("alpha".into()),
            FieldValue::String("   ".into()),
            FieldValue::Integer(2),
        ]);
        assert_eq!(list.as_plain_text(), "alpha 2");
    }

    #[test]
    fn unrestricted_envelopes_string_list_paths_type_names_and_u64_overflow() {
        // StringList error path has no dot before `[`.
        let bad_tags = json!(["rust", 123]);
        let errs = from_json_with_spec(
            &bad_tags,
            &FieldCoercionSpec::StringList,
            "data.tags",
            CoercionOptions::default(),
        )
        .unwrap_err();
        assert_eq!(errs.len(), 1);
        assert_eq!(errs[0].field_path, "data.tags[1]");

        // Unrestricted Replicator and Aesop (allowed_* = None) coerce envelopes without restricting block types.
        let rep = from_json_with_spec(
            &json!([{ "id": "b1", "type": "any_block", "title": "Hi" }]),
            &FieldCoercionSpec::Replicator {
                allowed_blocks: None,
            },
            "data.blocks",
            CoercionOptions::default(),
        )
        .unwrap();
        assert_eq!(rep.type_name(), "replicator");

        let aesop = from_json_with_spec(
            &json!([
                { "kind": "set", "id": "s1", "type": "any_set", "values": { "k": "v" } }
            ]),
            &FieldCoercionSpec::Aesop {
                allowed_sets: None,
                allow_markdown_input: false,
            },
            "data.content",
            CoercionOptions::default(),
        )
        .unwrap();
        assert_eq!(aesop.type_name(), "aesop");

        // u64 > i64::MAX widens to finite Float instead of wrapping.
        let huge = u64::MAX;
        let parsed: FieldValue = serde_json::from_str(&huge.to_string()).unwrap();
        assert!(matches!(parsed, FieldValue::Float(f) if f.is_finite()));
        let from_val = FieldValue::from_json_value(&json!(huge)).unwrap();
        assert!(matches!(from_val, FieldValue::Float(f) if f.is_finite()));

        // Unknown top-level keys preserved in Tier-1 form in exact insertion order.
        let mut raw = IndexMap::new();
        raw.insert("unknown_first".into(), json!("2026-12-01"));
        raw.insert("publish_date".into(), json!("2026-12-01"));
        raw.insert("unknown_last".into(), json!([]));
        let mut specs = IndexMap::new();
        specs.insert("publish_date".into(), FieldCoercionSpec::Date);
        let (coerced, errs) =
            coerce_map_with_specs(raw, &specs, "data", CoercionOptions::default());
        assert!(errs.is_empty());
        let keys: Vec<&str> = coerced.keys().map(String::as_str).collect();
        assert_eq!(keys, vec!["unknown_first", "publish_date", "unknown_last"]);
        assert_eq!(
            coerced.get("unknown_first"),
            Some(&FieldValue::String("2026-12-01".into()))
        );
        assert_eq!(
            coerced.get("publish_date"),
            Some(&FieldValue::Date(
                NaiveDate::from_ymd_opt(2026, 12, 1).unwrap()
            ))
        );
        assert_eq!(
            coerced.get("unknown_last"),
            Some(&FieldValue::List(vec![]))
        );

        // Verify type_name across all remaining variants.
        assert_eq!(FieldValue::Null.type_name(), "null");
        assert_eq!(FieldValue::Bool(true).type_name(), "boolean");
        assert_eq!(FieldValue::Integer(1).type_name(), "integer");
        assert_eq!(FieldValue::Float(1.0).type_name(), "float");
        assert_eq!(
            FieldValue::Date(NaiveDate::from_ymd_opt(2026, 12, 1).unwrap()).type_name(),
            "date"
        );
        assert_eq!(FieldValue::DateTime(Utc::now()).type_name(), "date-time");
        assert_eq!(FieldValue::String(String::new()).type_name(), "string");
        assert_eq!(FieldValue::List(vec![]).type_name(), "array");
        assert_eq!(FieldValue::Map(IndexMap::new()).type_name(), "object");
    }

    #[test]
    fn aesop_rejects_unknown_envelope_keys_on_prose_and_set() {
        let mut callout_fields = IndexMap::new();
        callout_fields.insert("tone".into(), FieldCoercionSpec::String);
        callout_fields.insert("body".into(), FieldCoercionSpec::String);
        let mut allowed_sets = IndexMap::new();
        allowed_sets.insert("callout".into(), callout_fields);

        let spec = FieldCoercionSpec::Aesop {
            allowed_sets: Some(allowed_sets),
            allow_markdown_input: false,
        };

        let payload = json!([
            {
                "kind": "prose",
                "node": { "type": "paragraph", "content": [{ "type": "text", "text": "Hi" }] },
                "extra": 1
            },
            {
                "kind": "set",
                "id": "01J00000000000000000000030",
                "type": "callout",
                "enabled": true,
                "values": { "tone": "tip" },
                "body": "Important notice"
            }
        ]);

        let errs = from_json_with_spec(&payload, &spec, "data.content", CoercionOptions::default())
            .unwrap_err();
        assert_eq!(errs.len(), 2);

        assert_eq!(errs[0].field_path, "data.content[0].extra");
        assert_eq!(errs[0].rule, "unknown_field");
        assert_eq!(
            errs[0].expected,
            "Only allowed Aesop prose envelope keys: [kind, node]"
        );
        assert_eq!(errs[0].actual, "1");
        assert_eq!(
            errs[0].fix_hint,
            "Remove unknown key 'extra' from the Aesop prose node envelope."
        );

        assert_eq!(errs[1].field_path, "data.content[1].body");
        assert_eq!(errs[1].rule, "unknown_field");
        assert_eq!(
            errs[1].expected,
            "Only allowed Aesop set envelope keys: [kind, id, type, enabled, values]"
        );
        assert_eq!(errs[1].actual, "Important notice");
        assert_eq!(
            errs[1].fix_hint,
            "Remove unknown key 'body' from the Aesop set envelope or move block fields inside 'values'."
        );
    }

    #[test]
    fn already_typed_replicator_and_aesop_idempotency_and_empty_id_consistency() {
        let mut hero_fields = IndexMap::new();
        hero_fields.insert("published".into(), FieldCoercionSpec::Date);
        let mut allowed_blocks = IndexMap::new();
        allowed_blocks.insert("hero".into(), hero_fields);
        let rep_spec = FieldCoercionSpec::Replicator {
            allowed_blocks: Some(allowed_blocks.clone()),
        };

        let mut callout_fields = IndexMap::new();
        callout_fields.insert("published".into(), FieldCoercionSpec::Date);
        let mut allowed_sets = IndexMap::new();
        allowed_sets.insert("callout".into(), callout_fields);
        let aesop_spec = FieldCoercionSpec::Aesop {
            allowed_sets: Some(allowed_sets),
            allow_markdown_input: false,
        };

        let auto_opts = CoercionOptions {
            generate_missing_block_ids: true,
            parse_markdown_aesop: false,
        };

        // 1. Replicator: already-typed value is idempotent, enforces allowed_blocks, and matches List on empty/whitespace id.
        let mut rep_vals = IndexMap::new();
        rep_vals.insert("published".into(), FieldValue::String("2026-12-01".into()));
        let typed_rep = FieldValue::Replicator(vec![ReplicatorBlock {
            id: "01J00000000000000000000040".into(),
            block_type: "hero".into(),
            enabled: true,
            values: rep_vals,
        }]);
        let coerced_once =
            coerce_value_with_spec(typed_rep, &rep_spec, "data.blocks", CoercionOptions::default())
                .unwrap();
        let coerced_twice = coerce_value_with_spec(
            coerced_once.clone(),
            &rep_spec,
            "data.blocks",
            CoercionOptions::default(),
        )
        .unwrap();
        assert_eq!(coerced_once, coerced_twice);

        // Unknown block type enforced on already-typed Replicator.
        let bad_typed_rep = FieldValue::Replicator(vec![ReplicatorBlock {
            id: "01J00000000000000000000041".into(),
            block_type: "unknown_hero".into(),
            enabled: true,
            values: IndexMap::new(),
        }]);
        let errs = coerce_value_with_spec(
            bad_typed_rep,
            &rep_spec,
            "data.blocks",
            CoercionOptions::default(),
        )
        .unwrap_err();
        assert_eq!(errs.len(), 1);
        assert_eq!(errs[0].field_path, "data.blocks[0].type");
        assert_eq!(errs[0].rule, "unknown_block_type");

        // Empty/whitespace `id` consistency across List and already-typed Replicator.
        for empty_id in ["", "   "] {
            let list_val = json!([{ "id": empty_id, "type": "hero" }]);
            let typed_val = FieldValue::Replicator(vec![ReplicatorBlock {
                id: empty_id.into(),
                block_type: "hero".into(),
                enabled: true,
                values: IndexMap::new(),
            }]);

            let list_err = from_json_with_spec(
                &list_val,
                &rep_spec,
                "data.blocks",
                CoercionOptions::default(),
            )
            .unwrap_err();
            let typed_err = coerce_value_with_spec(
                typed_val.clone(),
                &rep_spec,
                "data.blocks",
                CoercionOptions::default(),
            )
            .unwrap_err();
            assert_eq!(list_err, typed_err);
            assert_eq!(list_err[0].field_path, "data.blocks[0].id");
            assert_eq!(list_err[0].rule, "required");

            let FieldValue::Replicator(list_ok) =
                from_json_with_spec(&list_val, &rep_spec, "data.blocks", auto_opts).unwrap()
            else {
                panic!("expected replicator");
            };
            let FieldValue::Replicator(typed_ok) =
                coerce_value_with_spec(typed_val, &rep_spec, "data.blocks", auto_opts).unwrap()
            else {
                panic!("expected replicator");
            };
            assert!(ulid::Ulid::from_string(&list_ok[0].id).is_ok());
            assert!(ulid::Ulid::from_string(&typed_ok[0].id).is_ok());
        }

        // 2. Aesop: already-typed value is idempotent, enforces allowed_sets, and matches List on empty/whitespace id.
        let mut set_vals = IndexMap::new();
        set_vals.insert("published".into(), FieldValue::String("2026-12-01".into()));
        let typed_aesop = FieldValue::Aesop(vec![
            AesopNode::Prose {
                node: json!({ "type": "paragraph", "content": [{ "type": "text", "text": "Hello" }] }),
            },
            AesopNode::Set {
                id: "01J00000000000000000000042".into(),
                block_type: "callout".into(),
                enabled: true,
                values: set_vals,
            },
        ]);
        let aesop_once = coerce_value_with_spec(
            typed_aesop,
            &aesop_spec,
            "data.content",
            CoercionOptions::default(),
        )
        .unwrap();
        let aesop_twice = coerce_value_with_spec(
            aesop_once.clone(),
            &aesop_spec,
            "data.content",
            CoercionOptions::default(),
        )
        .unwrap();
        assert_eq!(aesop_once, aesop_twice);

        // Unknown set type enforced on already-typed Aesop.
        let bad_typed_aesop = FieldValue::Aesop(vec![AesopNode::Set {
            id: "01J00000000000000000000043".into(),
            block_type: "unknown_set".into(),
            enabled: true,
            values: IndexMap::new(),
        }]);
        let errs = coerce_value_with_spec(
            bad_typed_aesop,
            &aesop_spec,
            "data.content",
            CoercionOptions::default(),
        )
        .unwrap_err();
        assert_eq!(errs.len(), 1);
        assert_eq!(errs[0].field_path, "data.content[0].type");
        assert_eq!(errs[0].rule, "unknown_block_type");

        // Empty/whitespace `id` consistency across List and already-typed Aesop::Set.
        for empty_id in ["", "  "] {
            let list_val = json!([
                { "kind": "set", "id": empty_id, "type": "callout", "values": {} }
            ]);
            let typed_val = FieldValue::Aesop(vec![AesopNode::Set {
                id: empty_id.into(),
                block_type: "callout".into(),
                enabled: true,
                values: IndexMap::new(),
            }]);

            let list_err = from_json_with_spec(
                &list_val,
                &aesop_spec,
                "data.content",
                CoercionOptions::default(),
            )
            .unwrap_err();
            let typed_err = coerce_value_with_spec(
                typed_val.clone(),
                &aesop_spec,
                "data.content",
                CoercionOptions::default(),
            )
            .unwrap_err();
            assert_eq!(list_err, typed_err);
            assert_eq!(list_err[0].field_path, "data.content[0].id");
            assert_eq!(list_err[0].rule, "required");

            let FieldValue::Aesop(list_ok) =
                from_json_with_spec(&list_val, &aesop_spec, "data.content", auto_opts).unwrap()
            else {
                panic!("expected aesop");
            };
            let FieldValue::Aesop(typed_ok) =
                coerce_value_with_spec(typed_val, &aesop_spec, "data.content", auto_opts).unwrap()
            else {
                panic!("expected aesop");
            };
            let AesopNode::Set { id: list_id, .. } = &list_ok[0] else {
                panic!("expected aesop set");
            };
            let AesopNode::Set { id: typed_id, .. } = &typed_ok[0] else {
                panic!("expected aesop set");
            };
            assert!(ulid::Ulid::from_string(list_id).is_ok());
            assert!(ulid::Ulid::from_string(typed_id).is_ok());
        }
    }

    #[test]
    fn float_to_integer_and_number_boundary_cases() {
        #[allow(clippy::cast_precision_loss)]
        let min_i64_f64 = i64::MIN as f64;
        assert_eq!(
            coerce_value_with_spec(
                FieldValue::Float(min_i64_f64),
                &FieldCoercionSpec::Integer,
                "data.min_bound",
                CoercionOptions::default()
            ),
            Ok(FieldValue::Integer(i64::MIN))
        );

        // 2^63 (9_223_372_036_854_775_808.0) overflows i64::MAX and must be rejected.
        let overflow_errs = coerce_value_with_spec(
            FieldValue::Float(9_223_372_036_854_775_808.0_f64),
            &FieldCoercionSpec::Integer,
            "data.max_bound",
            CoercionOptions::default(),
        )
        .unwrap_err();
        assert_eq!(overflow_errs[0].field_path, "data.max_bound");
        assert_eq!(overflow_errs[0].rule, "type");

        // -0.0 coerces cleanly to Integer(0).
        assert_eq!(
            coerce_value_with_spec(
                FieldValue::Float(-0.0),
                &FieldCoercionSpec::Integer,
                "data.neg_zero",
                CoercionOptions::default()
            ),
            Ok(FieldValue::Integer(0))
        );

        // NaN, +Infinity, -Infinity rejected under both Integer and Number specs.
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            for spec in [FieldCoercionSpec::Integer, FieldCoercionSpec::Number] {
                let errs = coerce_value_with_spec(
                    FieldValue::Float(bad),
                    &spec,
                    "data.metric",
                    CoercionOptions::default(),
                )
                .unwrap_err();
                assert_eq!(errs[0].field_path, "data.metric");
                assert_eq!(errs[0].rule, "type");
            }
        }
    }

    #[test]
    fn rejects_reserved_replicator_keys_in_coercion_json_and_serialization() {
        for reserved in RESERVED_REPLICATOR_KEYS {
            let mut values = IndexMap::new();
            values.insert(reserved.to_owned(), FieldValue::String("override".into()));
            let block = FieldValue::Replicator(vec![ReplicatorBlock {
                id: "01J00000000000000000000099".into(),
                block_type: "hero".into(),
                enabled: true,
                values,
            }]);

            // 1. Tier-2 coercion rejects reserved keys in already-typed ReplicatorBlock values.
            let errs = coerce_value_with_spec(
                block.clone(),
                &FieldCoercionSpec::Replicator {
                    allowed_blocks: None,
                },
                "data.blocks",
                CoercionOptions::default(),
            )
            .unwrap_err();
            assert_eq!(errs[0].rule, "reserved_key");
            assert_eq!(errs[0].field_path, format!("data.blocks[0].{reserved}"));

            // 2. to_json_value rejects rather than silently overwriting the envelope.
            assert!(matches!(
                block.to_json_value(),
                Err(FieldValueError::ReservedBlockKey { ref key }) if key == reserved
            ));

            // 3. Serialize rejects rather than emitting duplicate YAML/JSON keys.
            assert!(serde_json::to_value(&block).is_err());
            assert!(
                serde_saphyr::to_string_with_options(&block, frontmatter_serializer_options())
                    .is_err()
            );
        }
    }

    #[test]
    fn float_matches_json_value_is_precision_safe_and_nan_safe() {
        // Symmetric precision safety beyond 2^53: 2^53 (9007199254740992) != 2^53 + 1.
        let two_53: i64 = 1i64 << 53;
        #[allow(clippy::cast_precision_loss)]
        let two_53_f64 = two_53 as f64;
        assert!(FieldValue::Float(two_53_f64).matches_json_value(&json!(two_53)));
        assert!(!FieldValue::Float(two_53_f64).matches_json_value(&json!(two_53 + 1)));
        assert!(!FieldValue::Integer(two_53 + 1).matches_json_value(&json!(two_53_f64)));

        // Exact integral float matches JSON integer.
        assert!(FieldValue::Float(42.0).matches_json_value(&json!(42)));
        assert!(!FieldValue::Float(42.5).matches_json_value(&json!(42)));

        // Non-finite floats never match and emit empty plain text.
        assert!(!FieldValue::Float(f64::NAN).matches_json_value(&json!(0)));
        assert_eq!(FieldValue::Float(f64::NAN).as_plain_text(), "");
        assert_eq!(FieldValue::Float(f64::INFINITY).as_plain_text(), "");
    }

    #[test]
    fn prosemirror_plain_text_guards_against_excessive_recursion_depth() {
        // Build a 100-level nested ProseMirror JSON tree exceeding MAX_PROSEMIRROR_DEPTH (64).
        let mut node = json!({ "type": "text", "text": "too deep" });
        for _ in 0..100 {
            node = json!({ "type": "blockquote", "content": [node] });
        }
        let doc = json!({
            "type": "doc",
            "content": [
                { "type": "paragraph", "content": [{ "type": "text", "text": "Shallow" }] },
                node
            ]
        });
        let val = FieldValue::Aesop(vec![AesopNode::Prose { node: doc }]);
        assert_eq!(val.as_plain_text(), "Shallow");
    }
}
