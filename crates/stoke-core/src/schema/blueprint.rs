//! YAML 1.2 Blueprint, Section, Global Block & Fieldset Registry parser and resolver.
//!
//! Enforces strict YAML 1.2 parsing (`max_anchors: 0`, zero alias-bomb surface, duplicate-key
//! rejection, 1 MiB file cap), `SafePath` filesystem sandboxing, recursive `import:` fieldset
//! expansion with left-to-right prefix composition, scope-relative condition rewriting, cycle
//! detection for both fieldsets and blocks (while permitting diamond DAGs), and Tier-2
//! Blueprint-aware [`FieldValue`] coercion.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use indexmap::IndexMap;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::fs::{SafePath, SafePathError};
use crate::schema::condition::{ConditionContext, ConditionExpr};
use crate::schema::field_value::{
    CoercionError, CoercionOptions, FieldCoercionSpec, FieldValue, RESERVED_REPLICATOR_KEYS,
    coerce_map_with_specs, coerce_value_with_spec, from_json_with_spec,
};
use crate::schema::fieldset::Fieldset;

/// Maximum raw YAML byte size for a single blueprint, fieldset, or block file (1 MiB).
pub const MAX_SCHEMA_YAML_BYTES: usize = 1_048_576;

/// Maximum recursive fieldset `import:` nesting depth.
pub const MAX_IMPORT_DEPTH: usize = 8;

/// Maximum nested schema container depth across `group`, `replicator`, and `aesop` blocks.
pub const MAX_NESTING_DEPTH: usize = 8;

/// Valid Control Panel 12-column grid field width percentages.
const VALID_FIELD_WIDTHS: [u8; 6] = [25, 33, 50, 66, 75, 100];

/// Returns the locked `serde-saphyr` v2.2 options for `blueprints/`, `fieldsets/`, and `blocks/`.
///
/// Enforces YAML 1.2 strict booleans, rejects duplicate keys, merge keys, non-finite floats,
/// and forbids YAML anchors/aliases completely (`max_anchors: 0`, zero alias-bomb surface).
#[must_use]
pub fn schema_yaml_options() -> serde_saphyr::Options {
    serde_saphyr::options! {
        strict_booleans: true,
        legacy_octal_numbers: false,
        leading_zero_numbers_as_strings: true,
        underscored_numbers_as_strings: true,
        duplicate_keys: serde_saphyr::DuplicateKeyPolicy::Error,
        merge_keys: serde_saphyr::MergeKeyPolicy::Error,
        non_finite_float_policy: serde_saphyr::NonFiniteFloatPolicy::Reject,
        budget: serde_saphyr::budget! {
            max_reader_input_bytes: Some(MAX_SCHEMA_YAML_BYTES),
            max_documents: 1,
            max_depth: 24,
            flow_nesting_limit: 16,
            max_events: 50_000,
            max_nodes: 25_000,
            max_total_scalar_bytes: MAX_SCHEMA_YAML_BYTES,
            max_anchors: 0,
            max_aliases: 0,
            max_recorded_anchor_events: 0,
            max_recorded_anchor_bytes: 0,
            max_merge_keys: 0,
            max_inclusion_depth: 0,
        },
        alias_limits: serde_saphyr::alias_limits! {
            max_total_replayed_events: 0,
            max_replay_stack_depth: 0,
            max_alias_expansions_per_anchor: 0,
        },
    }
}

/// Errors returned while loading, parsing, validating, or resolving Blueprints, Fieldsets, and Blocks.
#[derive(Debug, thiserror::Error)]
pub enum BlueprintError {
    /// Filesystem I/O failure while reading a schema directory or file.
    #[error("I/O error accessing schema path '{path}': {source}")]
    Io {
        /// Offending filesystem path.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Sandbox path validation or symlink-escape rejection from [`SafePath`].
    #[error("unsafe schema path: {0}")]
    SafePath(#[from] SafePathError),

    /// Schema YAML input exceeded [`MAX_SCHEMA_YAML_BYTES`].
    #[error("schema YAML size ({size} bytes) exceeds maximum allowed ({limit} bytes){}", path.as_ref().map_or_else(String::new, |p| format!(" at '{}'", p.display())))]
    FileTooLarge {
        /// Optional path on disk if loaded from a file.
        path: Option<PathBuf>,
        /// Observed byte count.
        size: usize,
        /// Configured byte limit.
        limit: usize,
    },

    /// YAML 1.2 parsing, schema shape, duplicate key, or security budget failure.
    #[error("failed to parse schema YAML{}: {source}", path.as_ref().map_or_else(String::new, |p| format!(" '{}'", p.display())))]
    YamlParse {
        /// Optional path on disk if loaded from a file.
        path: Option<PathBuf>,
        /// Underlying `serde-saphyr` error.
        #[source]
        source: Box<serde_saphyr::Error>,
    },

    /// A handle or namespace violated Stoke identifier syntax constraints.
    #[error("invalid {kind} handle '{value}' (must match ^[a-z0-9_]+$)")]
    InvalidHandle {
        /// Entity category (e.g. `"blueprint"`, `"fieldset"`, `"field"`, `"section"`, `"block"`).
        kind: &'static str,
        /// The offending handle value.
        value: String,
    },

    /// A non-empty `import:` prefix violated `^[a-z0-9_]+$`.
    #[error("invalid import prefix '{value}' (must match ^[a-z0-9_]+$)")]
    InvalidPrefix {
        /// The offending prefix value.
        value: String,
    },

    /// A field `width` was not one of `25, 33, 50, 66, 75, 100`.
    #[error("invalid width {width} on field '{handle}' (expected one of 25, 33, 50, 66, 75, 100)")]
    InvalidWidth {
        /// Handle of the field with the invalid width.
        handle: String,
        /// Offending width percentage.
        width: u8,
    },

    /// A `ValidationRule::Regex` pattern failed to compile with `regex::Regex::new`.
    #[error("invalid regex pattern '{pattern}' on field '{handle}': {message}")]
    InvalidRegex {
        /// Handle of the field declaring the regex.
        handle: String,
        /// Invalid regex source string.
        pattern: String,
        /// Regex compiler error message.
        message: String,
    },

    /// An `import:` referenced a fieldset handle not present in the registry.
    #[error("missing fieldset '{handle}' referenced by '{referenced_by}'")]
    MissingFieldset {
        /// Unresolved fieldset handle.
        handle: String,
        /// Blueprint, block, or fieldset that referenced it.
        referenced_by: String,
    },

    /// A `replicator` or `aesop` field referenced a block handle not present in the registry.
    #[error("missing block '{handle}' referenced by '{referenced_by}'")]
    MissingBlock {
        /// Unresolved block handle.
        handle: String,
        /// Blueprint, block, or fieldset that referenced it.
        referenced_by: String,
    },

    /// Two resolved fields within the same scope collided on the same handle.
    #[error("duplicate resolved field handle '{handle}' in '{blueprint}': first declared in {first_source}, collided with {second_source}")]
    DuplicateFieldHandle {
        /// Scope key (blueprint key, block key, fieldset handle, or group scope).
        blueprint: String,
        /// Conflicting resolved field handle.
        handle: String,
        /// Human-readable origin of the first declaration.
        first_source: String,
        /// Human-readable origin of the colliding declaration.
        second_source: String,
    },

    /// Two schema files on disk registered the same blueprint, fieldset, or block key.
    #[error("duplicate {kind} key '{key}' found at '{path}'")]
    DuplicateKey {
        /// Schema kind (`"blueprint"`, `"fieldset"`, or `"block"`).
        kind: &'static str,
        /// Conflicting registry key.
        key: String,
        /// Path of the second file attempting to register the key.
        path: PathBuf,
    },

    /// Circular fieldset `import:` graph detected during active-stack DFS.
    #[error("circular fieldset import: {}", cycle.join(" -> "))]
    CircularFieldsetImport {
        /// Ordered cycle path starting and ending at the repeated fieldset handle.
        cycle: Vec<String>,
    },

    /// Circular block reference graph detected across `replicator` / `aesop` sets.
    #[error("circular block reference: {}", cycle.join(" -> "))]
    CircularBlockReference {
        /// Ordered cycle path starting and ending at the repeated block handle.
        cycle: Vec<String>,
    },

    /// Recursive import or nested container depth exceeded safety limits.
    #[error("{kind} nesting depth exceeded maximum of {max_depth} while resolving '{context}'")]
    MaxNestingDepthExceeded {
        /// Nesting dimension (`"fieldset import"` or `"schema container"`).
        kind: &'static str,
        /// Configured maximum depth.
        max_depth: usize,
        /// Context scope where the limit was breached.
        context: String,
    },

    /// Field `config` or validation rule contained malformed structure for its [`FieldType`].
    #[error("invalid field config on '{handle}': {message}")]
    InvalidFieldConfig {
        /// Handle of the field with invalid config.
        handle: String,
        /// Detailed explanation of the configuration error.
        message: String,
    },

    /// A block schema declared or imported a top-level field handle reserved for the
    /// Replicator block envelope (`id`, `type`, or `enabled`).
    #[error("block '{block}' cannot declare reserved top-level field handle '{handle}' (from {declared_in})")]
    ReservedBlockFieldHandle {
        /// Handle or key of the offending block schema.
        block: String,
        /// Conflicting reserved field handle (`id`, `type`, or `enabled`).
        handle: String,
        /// Human-readable origin of the offending field declaration.
        declared_in: String,
    },

    /// A schema root or expected schema subdirectory was invalid (e.g. a regular file instead of directory).
    #[error("invalid schema directory '{path}': {message}")]
    InvalidDirectory {
        /// Offending directory path.
        path: PathBuf,
        /// Detailed explanation.
        message: String,
    },

    /// A form blueprint (`blueprints/forms/*`) declared or imported an admin-only CMS field type.
    #[error("form blueprint '{blueprint}' cannot use admin-only field type '{field_type}' on field '{handle}'")]
    DisallowedFormFieldType {
        /// Blueprint key (e.g. `"forms/contact"`).
        blueprint: String,
        /// Field handle using the disallowed type.
        handle: String,
        /// Disallowed CMS field type.
        field_type: FieldType,
    },

    /// A non-data [`PresentationItem`] had invalid configuration (e.g. invalid width or heading level).
    #[error("invalid presentation layout item: {message}")]
    InvalidPresentation {
        /// Detailed validation message.
        message: String,
    },
}

/// Runtime YAML Blueprint (or Global Block) schema definition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Blueprint {
    /// Unique snake_case handle matching `^[a-z0-9_]+$`.
    pub handle: String,
    /// Namespace path (e.g. `"collections/articles"`, `"globals"`, `"blocks"`).
    /// May be omitted in raw YAML and derived from relative directory path during disk load.
    #[serde(default)]
    pub namespace: String,
    /// Human-readable display title shown in the Control Panel and JSON Schema.
    pub title: String,
    /// Optional description for editors and MCP agents.
    #[serde(default)]
    pub description: Option<String>,
    /// Optional Control Panel icon identifier (e.g. `"file-text"`, `"sparkles"`).
    #[serde(default)]
    pub icon: Option<String>,
    /// Optional hex accent color for Craft-inspired Element Chips.
    #[serde(default)]
    pub color: Option<String>,
    /// Ordered sections preserving exact YAML declaration order.
    #[serde(default)]
    pub sections: IndexMap<String, BlueprintSection>,
}

/// A named layout section within a [`Blueprint`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlueprintSection {
    /// Human-readable section heading.
    pub display: String,
    /// Visual placement in the Control Panel editor (`main` or `sidebar`).
    #[serde(default)]
    pub placement: SectionPlacement,
    /// Ordered field entries (inline definitions or fieldset imports).
    #[serde(default)]
    pub fields: Vec<BlueprintFieldEntry>,
}

/// Visual placement column for a [`BlueprintSection`] in the Control Panel.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SectionPlacement {
    /// Primary content column.
    #[default]
    Main,
    /// Secondary metadata sidebar.
    Sidebar,
}

/// Non-data presentation layout kinds supported inside Blueprint sections (`T11.1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresentationKind {
    /// Section or form sub-heading (`<h2>`–`<h4>`).
    Heading,
    /// Explanatory plain-text paragraph (HTML-escaped in templates).
    Paragraph,
    /// Horizontal visual rule (`<hr>`).
    Divider,
    /// Vertical spacing block.
    Spacer,
}

impl PresentationKind {
    /// Canonical snake_case wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Heading => "heading",
            Self::Paragraph => "paragraph",
            Self::Divider => "divider",
            Self::Spacer => "spacer",
        }
    }
}

/// Non-data layout item inside a Blueprint section or fieldset (`heading`, `paragraph`, `divider`, `spacer`).
///
/// Carries no submitted value, is omitted from JSON Schema `properties` and submission rows, and
/// participates in visual Form Builder / template rendering via [`Blueprint::resolve_layout_items`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PresentationItem {
    /// Presentation kind discriminator (`heading`, `paragraph`, `divider`, `spacer`).
    pub presentation: PresentationKind,
    /// Optional stable identifier for drag-and-drop selection in visual builders.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Display text for `heading` and `paragraph` items (plain text, never raw HTML).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Heading level (`2`, `3`, or `4`, default `2`; applicable when `presentation == Heading`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<u8>,
    /// Grid width percentage (`25`, `33`, `50`, `66`, `75`, or `100`, default `100`).
    #[serde(default = "default_width")]
    pub width: u8,
    /// Conditional rule: item is shown only when this evaluates to `true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_when: Option<ConditionExpr>,
    /// Conditional rule: item is hidden whenever this evaluates to `true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hide_when: Option<ConditionExpr>,
}

impl PresentationItem {
    /// Evaluates presentation item visibility (`show_when` && `!hide_when`) against a root data map.
    #[must_use]
    pub fn is_visible(&self, data: &IndexMap<String, FieldValue>) -> bool {
        self.is_visible_in(&ConditionContext {
            root: data,
            local: data,
        })
    }

    /// Evaluates presentation item visibility (`show_when` && `!hide_when`) in a two-scope [`ConditionContext`].
    #[must_use]
    pub fn is_visible_in(&self, ctx: &ConditionContext<'_>) -> bool {
        let shown = self.show_when.as_ref().is_none_or(|c| c.evaluate_in(ctx));
        let hidden = self.hide_when.as_ref().is_some_and(|c| c.evaluate_in(ctx));
        shown && !hidden
    }
}

/// An entry inside a section's or fieldset's `fields` list: a fieldset `import:`, a non-data
/// `presentation:` layout item, or an inline [`FieldDefinition`].
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
#[allow(clippy::large_enum_variant)]
pub enum BlueprintFieldEntry {
    /// Reference to a reusable fieldset in `fieldsets/<import>.yaml` with optional handle prefix.
    Import {
        /// Target fieldset handle.
        import: String,
        /// Optional prefix prepended to imported handles and scope-relative conditions.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prefix: Option<String>,
    },
    /// Non-data presentation layout item (`heading`, `paragraph`, `divider`, `spacer`).
    Presentation(PresentationItem),
    /// Inline field definition.
    Inline(FieldDefinition),
}

impl<'de> Deserialize<'de> for BlueprintFieldEntry {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = Value::deserialize(deserializer)?;
        let Some(obj) = value.as_object() else {
            return Err(serde::de::Error::custom(
                "blueprint field entry must be a mapping with 'import', 'presentation', or inline field keys ('handle', 'display', 'type')",
            ));
        };

        if obj.contains_key("import") {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct RawImport {
                import: String,
                #[serde(default)]
                prefix: Option<String>,
            }

            let raw: RawImport =
                serde_json::from_value(value).map_err(serde::de::Error::custom)?;
            let normalized_prefix = raw.prefix.filter(|p| !p.is_empty());
            Ok(Self::Import {
                import: raw.import,
                prefix: normalized_prefix,
            })
        } else if obj.contains_key("presentation") {
            let item: PresentationItem =
                serde_json::from_value(value).map_err(serde::de::Error::custom)?;
            Ok(Self::Presentation(item))
        } else {
            let field: FieldDefinition =
                serde_json::from_value(value).map_err(serde::de::Error::custom)?;
            Ok(Self::Inline(field))
        }
    }
}

/// Definition of a single Blueprint field.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldDefinition {
    /// Field handle matching `^[a-z0-9_]+$`.
    pub handle: String,
    /// Human-readable label shown in the Control Panel and JSON Schema `"title"`.
    pub display: String,
    /// One of Stoke's 20 native field types (serialized as `"type"`).
    #[serde(rename = "type")]
    pub field_type: FieldType,
    /// Optional helper instructions for editors and AI agents.
    #[serde(default)]
    pub instructions: Option<String>,
    /// Whether this field is required when visible.
    #[serde(default)]
    pub required: bool,
    /// Whether this field can be overridden per-site (defaults to `false`).
    #[serde(default)]
    pub localizable: bool,
    /// Control Panel grid width percentage (`25`, `33`, `50`, `66`, `75`, or `100`).
    #[serde(default = "default_width")]
    pub width: u8,
    /// Optional default [`FieldValue`].
    #[serde(default)]
    pub default: Option<FieldValue>,
    /// Declarative validation rules enforced by the runtime validator and JSON Schema compiler.
    #[serde(default)]
    pub validate: Vec<ValidationRule>,
    /// Conditional rule: field is shown only when this evaluates to `true`.
    #[serde(default)]
    pub show_when: Option<ConditionExpr>,
    /// Conditional rule: field is hidden whenever this evaluates to `true`.
    #[serde(default)]
    pub hide_when: Option<ConditionExpr>,
    /// Field-type-specific configuration map in deterministic declaration order.
    #[serde(default)]
    pub config: IndexMap<String, Value>,
}

const fn default_width() -> u8 {
    100
}

/// All 20 native Stoke CMS field types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldType {
    /// Single-line plain text input.
    Text,
    /// Multi-line plain text input.
    Textarea,
    /// Markdown text input.
    Markdown,
    /// TipTap / ProseMirror structured rich-text document with inline block sets.
    Aesop,
    /// Ordered modular page-builder blocks (Statamic Replicator / Craft Matrix).
    Replicator,
    /// URL-safe slug (`^[a-z0-9]+(?:-[a-z0-9]+)*$`).
    Slug,
    /// Numeric scalar (integer or floating-point).
    Number,
    /// Boolean switch.
    Toggle,
    /// Single or multi-select option picker.
    Select,
    /// Multi-value checkbox group.
    Checkboxes,
    /// ISO calendar date (`YYYY-MM-DD`) or RFC 3339 date-time when `time_enabled: true`.
    Date,
    /// Standalone wall-clock time (`HH:MM` or `HH:MM:SS`).
    Time,
    /// Asset path reference(s) on a configured storage disk.
    Asset,
    /// Untrusted visitor file upload(s) isolated in private/ephemeral form storage.
    File,
    /// Entry relation reference(s) (ULID or slug).
    Entries,
    /// Taxonomy term reference(s) (slug or ULID).
    Terms,
    /// Structured discriminated link (`url`, `entry`, or `email`).
    Link,
    /// Source code snippet with optional language hint.
    Code,
    /// Hex color string (`#RGB`, `#RRGGBB`, or `#RRGGBBAA`).
    Color,
    /// Nested field group holding child [`BlueprintFieldEntry`] definitions.
    Group,
}

impl FieldType {
    /// All 20 native [`FieldType`] variants in canonical order.
    pub const ALL: [Self; 20] = [
        Self::Text,
        Self::Textarea,
        Self::Markdown,
        Self::Aesop,
        Self::Replicator,
        Self::Slug,
        Self::Number,
        Self::Toggle,
        Self::Select,
        Self::Checkboxes,
        Self::Date,
        Self::Time,
        Self::Asset,
        Self::File,
        Self::Entries,
        Self::Terms,
        Self::Link,
        Self::Code,
        Self::Color,
        Self::Group,
    ];

    /// Returns the canonical snake_case wire name of this field type.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Textarea => "textarea",
            Self::Markdown => "markdown",
            Self::Aesop => "aesop",
            Self::Replicator => "replicator",
            Self::Slug => "slug",
            Self::Number => "number",
            Self::Toggle => "toggle",
            Self::Select => "select",
            Self::Checkboxes => "checkboxes",
            Self::Date => "date",
            Self::Time => "time",
            Self::Asset => "asset",
            Self::File => "file",
            Self::Entries => "entries",
            Self::Terms => "terms",
            Self::Link => "link",
            Self::Code => "code",
            Self::Color => "color",
            Self::Group => "group",
        }
    }

    /// Returns `true` when this field type is safe to expose on public visitor forms (`blueprints/forms/*`).
    ///
    /// Admin-only CMS fieldtypes (`aesop`, `replicator`, `entries`, `terms`, `asset`, `slug`,
    /// `code`, `markdown`, `link`) return `false` so public forms never expose internal CMS
    /// relations, media libraries, or ProseMirror payloads.
    #[must_use]
    pub const fn is_form_safe(self) -> bool {
        matches!(
            self,
            Self::Text
                | Self::Textarea
                | Self::Number
                | Self::Toggle
                | Self::Select
                | Self::Checkboxes
                | Self::Date
                | Self::Time
                | Self::Color
                | Self::File
                | Self::Group
        )
    }
}

impl fmt::Display for FieldType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// All 15 declarative validation rules attachable to a [`FieldDefinition`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "rule", rename_all = "snake_case", deny_unknown_fields)]
pub enum ValidationRule {
    /// Field must be present and non-empty when visible.
    Required,
    /// Boolean consent/terms toggle must be explicitly accepted (`true`).
    Accepted,
    /// Minimum Unicode scalar character length.
    MinLength {
        /// Inclusive lower bound.
        value: usize,
    },
    /// Maximum Unicode scalar character length.
    MaxLength {
        /// Inclusive upper bound.
        value: usize,
    },
    /// Minimum numeric value.
    Min {
        /// Inclusive lower bound.
        value: f64,
    },
    /// Maximum numeric value.
    Max {
        /// Inclusive upper bound.
        value: f64,
    },
    /// Regular expression constraint (compiled and verified at schema load time).
    Regex {
        /// Rust `regex` pattern string.
        pattern: String,
        /// Optional custom diagnostic message shown on mismatch.
        #[serde(default)]
        message: Option<String>,
    },
    /// Structural email address format check.
    Email,
    /// International/local phone number format check (7–15 digits, optional `+`, standard separators).
    Phone,
    /// Absolute `http(s)://` URL or site-relative `/path` check.
    Url,
    /// Value must be unique across sibling entries in the same `(collection, site)`.
    UniqueInCollection,
    /// Restricts scalar or array items to an explicit allowlist of string values.
    AllowedValues {
        /// Allowed string options.
        values: Vec<String>,
    },
    /// Restricts asset or file upload MIME types (supports exact MIME types or wildcards like `"image/*"`).
    AllowedMimeTypes {
        /// Allowed MIME patterns.
        types: Vec<String>,
    },
    /// Maximum number of items in a list, relation, asset/file array, or replicator.
    MaxItems {
        /// Inclusive upper bound.
        value: usize,
    },
    /// Minimum number of items in a list, relation, asset/file array, or replicator.
    MinItems {
        /// Inclusive lower bound.
        value: usize,
    },
}

/// An interleaved resolved layout element emitted by [`Blueprint::resolve_layout_items`],
/// preserving both data-bearing fields and non-data [`PresentationItem`] elements in exact YAML order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum ResolvedLayoutItem {
    /// Data-bearing Blueprint field.
    Field(ResolvedField),
    /// Non-data presentation element (`heading`, `paragraph`, `divider`, `spacer`).
    Presentation {
        /// Section key where this item was declared or imported.
        section: String,
        /// Visual placement of the owning section.
        placement: SectionPlacement,
        /// Resolved presentation item with any prefix-rewritten `show_when`/`hide_when` conditions.
        item: PresentationItem,
        /// Human-readable provenance string.
        source: String,
    },
}

/// A flattened, fully resolved field emitted by [`Blueprint::resolve_fields`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedField {
    /// Section key where this field was declared or imported.
    pub section: String,
    /// Visual placement of the owning section.
    pub placement: SectionPlacement,
    /// Fully prefixed, condition-rewritten field definition (with resolved `Group` children).
    pub field: FieldDefinition,
    /// Human-readable provenance string for duplicate-handle diagnostics.
    pub source: String,
}

impl FieldDefinition {
    /// Resolves inline and fieldset-imported child fields of a [`FieldType::Group`] field.
    ///
    /// Returns an empty `Vec` for non-group fields or malformed configs.
    #[must_use]
    pub fn resolve_group_children(
        &self,
        fieldsets: &HashMap<String, Arc<Fieldset>>,
        blocks: &HashMap<String, Arc<Blueprint>>,
    ) -> Vec<Self> {
        if self.field_type != FieldType::Group {
            return Vec::new();
        }
        let Ok(raw_entries) = parse_group_entries(&self.handle, &self.config) else {
            return Vec::new();
        };
        let mut resolved = Vec::new();
        let mut seen = HashMap::new();
        let mut active_fieldsets = Vec::new();
        let mut active_blocks = Vec::new();
        let group_scope = format!("group '{}'", self.handle);
        let source = format!("group '{}' (inline)", self.handle);
        if expand_entries_into(
            &raw_entries,
            &group_scope,
            &self.handle,
            SectionPlacement::Main,
            "",
            &source,
            fieldsets,
            blocks,
            &mut active_fieldsets,
            &mut active_blocks,
            0,
            1,
            &mut seen,
            &mut resolved,
        )
        .is_err()
        {
            return Vec::new();
        }
        resolved.into_iter().map(|rf| rf.field).collect()
    }

    /// Returns `true` when this container field (`group`, `replicator`, or `aesop`) has at least
    /// one nested descendant field marked `localizable: true`.
    #[must_use]
    pub fn has_nested_localizable(
        &self,
        fieldsets: &HashMap<String, Arc<Fieldset>>,
        blocks: &HashMap<String, Arc<Blueprint>>,
    ) -> bool {
        self.has_nested_localizable_with_resolved(fieldsets, blocks, None)
    }

    /// Same as [`Self::has_nested_localizable`], reusing pre-resolved block blueprints when
    /// available (e.g. from `ContentGraph::resolved_blueprints`) and memoizing negative block
    /// outcomes by depth to prevent exponential backtracking on cyclic or unrestricted block graphs.
    #[must_use]
    pub fn has_nested_localizable_with_resolved(
        &self,
        fieldsets: &HashMap<String, Arc<Fieldset>>,
        blocks: &HashMap<String, Arc<Blueprint>>,
        resolved_blueprints: Option<&HashMap<String, Arc<Vec<ResolvedField>>>>,
    ) -> bool {
        // Maps block handle -> shallowest depth at which it was proven to have NO nested
        // localizable field within `MAX_NESTING_DEPTH`. Because reaching a localizable leaf along
        // any walk of length < MAX_NESTING_DEPTH is equivalent to reaching it along a simple path
        // of length < MAX_NESTING_DEPTH, memoizing `(block, min_failed_depth)` is exact and bounds
        // traversal to O(blocks * MAX_NESTING_DEPTH).
        let mut min_failed_depth: HashMap<String, usize> = HashMap::new();
        self.has_nested_localizable_inner(
            fieldsets,
            blocks,
            resolved_blueprints,
            0,
            &mut min_failed_depth,
        )
    }

    fn has_nested_localizable_inner(
        &self,
        fieldsets: &HashMap<String, Arc<Fieldset>>,
        blocks: &HashMap<String, Arc<Blueprint>>,
        resolved_blueprints: Option<&HashMap<String, Arc<Vec<ResolvedField>>>>,
        depth: usize,
        min_failed_depth: &mut HashMap<String, usize>,
    ) -> bool {
        if depth >= MAX_NESTING_DEPTH {
            return false;
        }
        match self.field_type {
            FieldType::Group => self
                .resolve_group_children(fieldsets, blocks)
                .iter()
                .any(|child| {
                    child.localizable
                        || child.has_nested_localizable_inner(
                            fieldsets,
                            blocks,
                            resolved_blueprints,
                            depth + 1,
                            min_failed_depth,
                        )
                }),
            FieldType::Replicator | FieldType::Aesop => {
                let key = if self.field_type == FieldType::Replicator {
                    "blocks"
                } else {
                    "sets"
                };
                let allowed: Vec<String> = match extract_handle_list(&self.handle, &self.config, key)
                {
                    Ok(Some(list)) => list,
                    Ok(None) => blocks.keys().cloned().collect(),
                    Err(_) => return false,
                };
                for handle in allowed {
                    if min_failed_depth
                        .get(&handle)
                        .is_some_and(|&failed_at| failed_at <= depth)
                    {
                        continue;
                    }
                    let Some(block_bp) = blocks.get(&handle) else {
                        continue;
                    };
                    let cached_fields = resolved_blueprints
                        .and_then(|map| map.get(&block_bp.key()))
                        .cloned();
                    let owned_fields;
                    let fields_slice: &[ResolvedField] = if let Some(ref cached) = cached_fields {
                        cached.as_slice()
                    } else {
                        match block_bp.resolve_fields(fieldsets, blocks) {
                            Ok(fields) => {
                                owned_fields = fields;
                                owned_fields.as_slice()
                            }
                            Err(_) => {
                                min_failed_depth
                                    .entry(handle)
                                    .and_modify(|d| *d = (*d).min(depth))
                                    .or_insert(depth);
                                continue;
                            }
                        }
                    };
                    let found = fields_slice.iter().any(|rf| {
                        rf.field.localizable
                            || rf.field.has_nested_localizable_inner(
                                fieldsets,
                                blocks,
                                resolved_blueprints,
                                depth + 1,
                                min_failed_depth,
                            )
                    });
                    if found {
                        return true;
                    }
                    min_failed_depth
                        .entry(handle)
                        .and_modify(|d| *d = (*d).min(depth))
                        .or_insert(depth);
                }
                false
            }
            _ => false,
        }
    }

    /// Evaluates field visibility (`show_when` && `!hide_when`) against a root data map.
    #[must_use]
    pub fn is_visible(&self, data: &IndexMap<String, FieldValue>) -> bool {
        self.is_visible_in(&ConditionContext {
            root: data,
            local: data,
        })
    }

    /// Evaluates field visibility (`show_when` && `!hide_when`) in a two-scope [`ConditionContext`].
    #[must_use]
    pub fn is_visible_in(&self, ctx: &ConditionContext<'_>) -> bool {
        let shown = self.show_when.as_ref().is_none_or(|c| c.evaluate_in(ctx));
        let hidden = self.hide_when.as_ref().is_some_and(|c| c.evaluate_in(ctx));
        shown && !hidden
    }

    /// Determines whether this field stores multiple values (an array) or a single scalar,
    /// following the locked R1.1 §2.3 priority order:
    ///
    /// - For `Checkboxes`: always `true`.
    /// - For `Select`: `config.multiple` (default `false`).
    /// - For `Asset`, `Entries`, `Terms`:
    ///   1. Explicit `config.multiple` (`Some(true)` -> `true`, `Some(false)` -> `false`).
    ///   2. Explicit `max_items == Some(1)` (from `config.max_items` or `ValidationRule::MaxItems`) -> `false`.
    ///   3. Explicit `max_items > Some(1)` or `min_items.is_some()` -> `true`.
    ///   4. Default by type: `Asset` -> `false`, `Entries` / `Terms` -> `true`.
    #[must_use]
    pub fn is_multiple(&self) -> bool {
        match self.field_type {
            FieldType::Checkboxes => true,
            FieldType::Select => self
                .config
                .get("multiple")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            FieldType::Asset | FieldType::File | FieldType::Entries | FieldType::Terms => {
                // 1. Explicit `config.multiple` always wins.
                if let Some(explicit) = self.config.get("multiple").and_then(Value::as_bool) {
                    return explicit;
                }

                // 2. Check explicit `max_items` / `max_files` from config or validation rules.
                let config_max = match (
                    self.config.get("max_items").and_then(Value::as_u64),
                    self.config.get("max_files").and_then(Value::as_u64),
                ) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
                let rule_max = self.validate.iter().find_map(|rule| match rule {
                    ValidationRule::MaxItems { value } => Some(*value as u64),
                    _ => None,
                });
                let max_items = match (config_max, rule_max) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };

                if max_items == Some(1) {
                    return false;
                }

                // 3. `max_items > 1` or any `min_items` implies array mode.
                let has_min_items = self.config.get("min_items").and_then(Value::as_u64).is_some()
                    || self
                        .validate
                        .iter()
                        .any(|rule| matches!(rule, ValidationRule::MinItems { .. }));
                if max_items.is_some_and(|m| m > 1) || has_min_items {
                    return true;
                }

                // 4. Default by field type (`Asset` and `File` default to single).
                !matches!(self.field_type, FieldType::Asset | FieldType::File)
            }
            _ => false,
        }
    }

    /// Compiles this [`FieldDefinition`] into a [`FieldCoercionSpec`] for Tier-2 coercion.
    pub fn to_coercion_spec(
        &self,
        fieldsets: &HashMap<String, Arc<Fieldset>>,
        blocks: &HashMap<String, Arc<Blueprint>>,
    ) -> Result<FieldCoercionSpec, BlueprintError> {
        let mut active_fieldsets = Vec::new();
        let mut active_blocks = Vec::new();
        self.to_coercion_spec_inner(
            fieldsets,
            blocks,
            &mut active_fieldsets,
            &mut active_blocks,
            0,
            0,
        )
    }

    fn to_coercion_spec_inner(
        &self,
        fieldsets: &HashMap<String, Arc<Fieldset>>,
        blocks: &HashMap<String, Arc<Blueprint>>,
        active_fieldsets: &mut Vec<String>,
        active_blocks: &mut Vec<String>,
        import_depth: usize,
        nesting_depth: usize,
    ) -> Result<FieldCoercionSpec, BlueprintError> {
        match self.field_type {
            FieldType::Text
            | FieldType::Textarea
            | FieldType::Markdown
            | FieldType::Slug
            | FieldType::Code
            | FieldType::Color
            | FieldType::Time => Ok(FieldCoercionSpec::String),

            FieldType::Toggle => Ok(FieldCoercionSpec::Bool),

            FieldType::Number => {
                if self.config.get("integer").and_then(Value::as_bool) == Some(true) {
                    Ok(FieldCoercionSpec::Integer)
                } else {
                    Ok(FieldCoercionSpec::Number)
                }
            }

            FieldType::Date => {
                if self.config.get("time_enabled").and_then(Value::as_bool) == Some(true) {
                    Ok(FieldCoercionSpec::DateTime)
                } else {
                    Ok(FieldCoercionSpec::Date)
                }
            }

            FieldType::Select
            | FieldType::Checkboxes
            | FieldType::Asset
            | FieldType::File
            | FieldType::Entries
            | FieldType::Terms => {
                if self.is_multiple() {
                    Ok(FieldCoercionSpec::StringList)
                } else {
                    Ok(FieldCoercionSpec::String)
                }
            }

            FieldType::Link => Ok(FieldCoercionSpec::Link),

            FieldType::Group => {
                let next_depth = nesting_depth + 1;
                if next_depth > MAX_NESTING_DEPTH {
                    return Err(BlueprintError::MaxNestingDepthExceeded {
                        kind: "schema container",
                        max_depth: MAX_NESTING_DEPTH,
                        context: self.handle.clone(),
                    });
                }
                let raw_entries = parse_group_entries(&self.handle, &self.config)?;
                let mut resolved_children = Vec::new();
                let mut seen_child_handles = HashMap::new();
                let group_scope = format!("group '{}'", self.handle);
                expand_entries_into(
                    &raw_entries,
                    &group_scope,
                    &self.handle,
                    SectionPlacement::Main,
                    "",
                    &format!("group '{}' (inline)", self.handle),
                    fieldsets,
                    blocks,
                    active_fieldsets,
                    active_blocks,
                    import_depth,
                    next_depth,
                    &mut seen_child_handles,
                    &mut resolved_children,
                )?;
                let mut child_specs = IndexMap::with_capacity(resolved_children.len());
                for resolved in resolved_children {
                    let spec = resolved.field.to_coercion_spec_inner(
                        fieldsets,
                        blocks,
                        active_fieldsets,
                        active_blocks,
                        import_depth,
                        next_depth,
                    )?;
                    child_specs.insert(resolved.field.handle, spec);
                }
                Ok(FieldCoercionSpec::Group(child_specs))
            }

            FieldType::Replicator => {
                let allowed_blocks = match extract_handle_list(&self.handle, &self.config, "blocks")?
                {
                    Some(handles) => {
                        let map = build_block_coercion_specs(
                            &self.handle,
                            &handles,
                            fieldsets,
                            blocks,
                            active_fieldsets,
                            active_blocks,
                            import_depth,
                            nesting_depth,
                        )?;
                        Some(map)
                    }
                    None => None,
                };
                Ok(FieldCoercionSpec::Replicator { allowed_blocks })
            }

            FieldType::Aesop => {
                let allow_markdown_input = self
                    .config
                    .get("allow_markdown_input")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let allowed_sets = match extract_handle_list(&self.handle, &self.config, "sets")? {
                    Some(handles) => {
                        let map = build_block_coercion_specs(
                            &self.handle,
                            &handles,
                            fieldsets,
                            blocks,
                            active_fieldsets,
                            active_blocks,
                            import_depth,
                            nesting_depth,
                        )?;
                        Some(map)
                    }
                    None => None,
                };
                Ok(FieldCoercionSpec::Aesop {
                    allowed_sets,
                    allow_markdown_input,
                })
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_block_coercion_specs(
    owner_handle: &str,
    block_handles: &[String],
    fieldsets: &HashMap<String, Arc<Fieldset>>,
    blocks: &HashMap<String, Arc<Blueprint>>,
    active_fieldsets: &mut Vec<String>,
    active_blocks: &mut Vec<String>,
    import_depth: usize,
    nesting_depth: usize,
) -> Result<IndexMap<String, IndexMap<String, FieldCoercionSpec>>, BlueprintError> {
    let next_depth = nesting_depth + 1;
    if next_depth > MAX_NESTING_DEPTH {
        return Err(BlueprintError::MaxNestingDepthExceeded {
            kind: "schema container",
            max_depth: MAX_NESTING_DEPTH,
            context: owner_handle.to_owned(),
        });
    }

    let mut allowed = IndexMap::with_capacity(block_handles.len());
    for block_handle in block_handles {
        if let Some(pos) = active_blocks.iter().position(|b| b == block_handle) {
            let mut cycle = active_blocks[pos..].to_vec();
            cycle.push(block_handle.clone());
            return Err(BlueprintError::CircularBlockReference { cycle });
        }

        let block = blocks
            .get(block_handle)
            .ok_or_else(|| BlueprintError::MissingBlock {
                handle: block_handle.clone(),
                referenced_by: owner_handle.to_owned(),
            })?;

        active_blocks.push(block_handle.clone());
        let resolved_result = block.resolve_fields_inner(
            fieldsets,
            blocks,
            active_fieldsets,
            active_blocks,
            import_depth,
            next_depth,
        );
        let resolved_fields = match resolved_result {
            Ok(fields) => fields,
            Err(err) => {
                active_blocks.pop();
                return Err(err);
            }
        };

        let mut field_specs = IndexMap::with_capacity(resolved_fields.len());
        for rf in resolved_fields {
            match rf.field.to_coercion_spec_inner(
                fieldsets,
                blocks,
                active_fieldsets,
                active_blocks,
                import_depth,
                next_depth,
            ) {
                Ok(spec) => {
                    field_specs.insert(rf.field.handle, spec);
                }
                Err(err) => {
                    active_blocks.pop();
                    return Err(err);
                }
            }
        }
        active_blocks.pop();
        allowed.insert(block_handle.clone(), field_specs);
    }

    Ok(allowed)
}

impl Blueprint {
    /// Parses and syntactically validates a [`Blueprint`] from a raw YAML 1.2 string.
    ///
    /// Enforces [`MAX_SCHEMA_YAML_BYTES`], parses under [`schema_yaml_options()`] (strict YAML 1.2
    /// booleans, zero anchors/aliases, duplicate-key rejection), and validates handles, namespace,
    /// section keys, field widths, regex rules, and config shapes.
    pub fn from_yaml_str(yaml: &str) -> Result<Self, BlueprintError> {
        if yaml.len() > MAX_SCHEMA_YAML_BYTES {
            return Err(BlueprintError::FileTooLarge {
                path: None,
                size: yaml.len(),
                limit: MAX_SCHEMA_YAML_BYTES,
            });
        }
        let cleaned = yaml.strip_prefix('\u{FEFF}').unwrap_or(yaml);
        let blueprint: Self = serde_saphyr::from_str_with_options(cleaned, schema_yaml_options())
            .map_err(|source| BlueprintError::YamlParse {
                path: None,
                source: Box::new(source),
            })?;
        blueprint.validate_syntax()?;
        Ok(blueprint)
    }

    /// Returns the canonical registry key (`"<namespace>/<handle>"` when `namespace` is non-empty,
    /// or `"<handle>"` otherwise).
    #[must_use]
    pub fn key(&self) -> String {
        if self.namespace.is_empty() {
            self.handle.clone()
        } else {
            format!("{}/{}", self.namespace, self.handle)
        }
    }

    /// Returns `true` when this blueprint belongs to the public forms namespace (`blueprints/forms/*`).
    #[must_use]
    pub fn is_form_blueprint(&self) -> bool {
        self.namespace == "forms" || self.namespace.starts_with("forms/")
    }

    /// Expands all `import:` fieldset directives (composing prefixes left-to-right and rewriting
    /// scope-relative `show_when`/`hide_when` paths), resolves nested `Group` child fields in fresh
    /// local scopes, detects duplicate resolved handles, and validates acyclic fieldset and block
    /// reference graphs while preserving exact YAML declaration order.
    ///
    /// Non-data [`BlueprintFieldEntry::Presentation`] items are omitted; use
    /// [`Self::resolve_layout_items`] when rendering forms or visual builders.
    pub fn resolve_fields(
        &self,
        fieldsets: &HashMap<String, Arc<Fieldset>>,
        blocks: &HashMap<String, Arc<Blueprint>>,
    ) -> Result<Vec<ResolvedField>, BlueprintError> {
        self.validate_syntax()?;
        let mut active_fieldsets = Vec::new();
        let mut active_blocks = Vec::new();
        if self.namespace == "blocks" {
            active_blocks.push(self.handle.clone());
        }
        self.resolve_fields_inner(
            fieldsets,
            blocks,
            &mut active_fieldsets,
            &mut active_blocks,
            0,
            0,
        )
    }

    /// Resolves both data-bearing fields and non-data [`PresentationItem`] elements in exact YAML
    /// declaration order (expanding `import:` fieldsets and rewriting `show_when`/`hide_when` paths).
    pub fn resolve_layout_items(
        &self,
        fieldsets: &HashMap<String, Arc<Fieldset>>,
        blocks: &HashMap<String, Arc<Blueprint>>,
    ) -> Result<Vec<ResolvedLayoutItem>, BlueprintError> {
        self.validate_syntax()?;
        let mut active_fieldsets = Vec::new();
        let mut active_blocks = Vec::new();
        if self.namespace == "blocks" {
            active_blocks.push(self.handle.clone());
        }
        let scope_name = self.key();
        let is_form = self.is_form_blueprint();
        let mut resolved_items = Vec::new();
        let mut seen_handles: HashMap<String, String> = HashMap::new();

        for (section_key, section) in &self.sections {
            validate_handle("section", section_key)?;
            let inline_source = format!("section '{section_key}' (inline)");
            expand_layout_items_into(
                &section.fields,
                &scope_name,
                section_key,
                section.placement,
                "",
                &inline_source,
                is_form,
                fieldsets,
                blocks,
                &mut active_fieldsets,
                &mut active_blocks,
                0,
                0,
                &mut seen_handles,
                &mut resolved_items,
            )?;
        }

        if self.namespace == "blocks" {
            for item in &resolved_items {
                if let ResolvedLayoutItem::Field(rf) = item
                    && RESERVED_REPLICATOR_KEYS.contains(&rf.field.handle.as_str())
                {
                    return Err(BlueprintError::ReservedBlockFieldHandle {
                        block: self.handle.clone(),
                        handle: rf.field.handle.clone(),
                        declared_in: rf.source.clone(),
                    });
                }
            }
        }

        Ok(resolved_items)
    }

    pub(crate) fn validate_syntax(&self) -> Result<(), BlueprintError> {
        validate_handle("blueprint", &self.handle)?;
        validate_namespace(&self.namespace)?;
        let is_form = self.is_form_blueprint();
        let scope_name = self.key();
        for (section_key, section) in &self.sections {
            validate_handle("section", section_key)?;
            validate_field_entries(&section.fields, 0)?;
            if is_form {
                validate_form_safe_entries(&scope_name, &section.fields, 0)?;
            }
        }
        Ok(())
    }

    fn resolve_fields_inner(
        &self,
        fieldsets: &HashMap<String, Arc<Fieldset>>,
        blocks: &HashMap<String, Arc<Blueprint>>,
        active_fieldsets: &mut Vec<String>,
        active_blocks: &mut Vec<String>,
        import_depth: usize,
        nesting_depth: usize,
    ) -> Result<Vec<ResolvedField>, BlueprintError> {
        let scope_name = self.key();
        let mut resolved = Vec::new();
        let mut seen_handles: HashMap<String, String> = HashMap::new();

        for (section_key, section) in &self.sections {
            validate_handle("section", section_key)?;
            let inline_source = format!("section '{section_key}' (inline)");
            expand_entries_into(
                &section.fields,
                &scope_name,
                section_key,
                section.placement,
                "",
                &inline_source,
                fieldsets,
                blocks,
                active_fieldsets,
                active_blocks,
                import_depth,
                nesting_depth,
                &mut seen_handles,
                &mut resolved,
            )?;
        }

        if self.namespace == "blocks" {
            for rf in &resolved {
                if RESERVED_REPLICATOR_KEYS.contains(&rf.field.handle.as_str()) {
                    return Err(BlueprintError::ReservedBlockFieldHandle {
                        block: self.handle.clone(),
                        handle: rf.field.handle.clone(),
                        declared_in: rf.source.clone(),
                    });
                }
            }
        }

        if self.is_form_blueprint() {
            for rf in &resolved {
                validate_form_safe_field(&scope_name, &rf.field, 0)?;
            }
        }

        Ok(resolved)
    }
}

#[allow(clippy::too_many_arguments)]
fn expand_layout_items_into(
    entries: &[BlueprintFieldEntry],
    scope_name: &str,
    section_key: &str,
    placement: SectionPlacement,
    active_prefix: &str,
    current_source: &str,
    enforce_form_safe: bool,
    fieldsets: &HashMap<String, Arc<Fieldset>>,
    blocks: &HashMap<String, Arc<Blueprint>>,
    active_fieldsets: &mut Vec<String>,
    active_blocks: &mut Vec<String>,
    import_depth: usize,
    nesting_depth: usize,
    seen_handles: &mut HashMap<String, String>,
    out: &mut Vec<ResolvedLayoutItem>,
) -> Result<(), BlueprintError> {
    for entry in entries {
        match entry {
            BlueprintFieldEntry::Import { import, prefix } => {
                validate_handle("fieldset", import)?;
                let seg = match prefix.as_deref() {
                    None | Some("") => "",
                    Some(p) => {
                        validate_prefix(p)?;
                        p
                    }
                };
                if let Some(pos) = active_fieldsets.iter().position(|h| h == import) {
                    let mut cycle = active_fieldsets[pos..].to_vec();
                    cycle.push(import.clone());
                    return Err(BlueprintError::CircularFieldsetImport { cycle });
                }
                let next_import_depth = import_depth + 1;
                if next_import_depth > MAX_IMPORT_DEPTH {
                    return Err(BlueprintError::MaxNestingDepthExceeded {
                        kind: "fieldset import",
                        max_depth: MAX_IMPORT_DEPTH,
                        context: scope_name.to_owned(),
                    });
                }
                let fieldset =
                    fieldsets
                        .get(import)
                        .ok_or_else(|| BlueprintError::MissingFieldset {
                            handle: import.clone(),
                            referenced_by: scope_name.to_owned(),
                        })?;
                let next_prefix = format!("{active_prefix}{seg}");
                let import_source = if next_prefix.is_empty() {
                    format!("section '{section_key}' (import '{import}')")
                } else {
                    format!(
                        "section '{section_key}' (import '{import}' with prefix '{next_prefix}')"
                    )
                };
                active_fieldsets.push(import.clone());
                let res = expand_layout_items_into(
                    &fieldset.fields,
                    scope_name,
                    section_key,
                    placement,
                    &next_prefix,
                    &import_source,
                    enforce_form_safe,
                    fieldsets,
                    blocks,
                    active_fieldsets,
                    active_blocks,
                    next_import_depth,
                    nesting_depth,
                    seen_handles,
                    out,
                );
                active_fieldsets.pop();
                res?;
            }
            BlueprintFieldEntry::Presentation(item) => {
                validate_presentation_item(item)?;
                let mut resolved_item = item.clone();
                if !active_prefix.is_empty() {
                    resolved_item.show_when = resolved_item
                        .show_when
                        .as_ref()
                        .map(|cond| cond.with_prefix(active_prefix));
                    resolved_item.hide_when = resolved_item
                        .hide_when
                        .as_ref()
                        .map(|cond| cond.with_prefix(active_prefix));
                }
                out.push(ResolvedLayoutItem::Presentation {
                    section: section_key.to_owned(),
                    placement,
                    item: resolved_item,
                    source: current_source.to_owned(),
                });
            }
            BlueprintFieldEntry::Inline(_) => {
                let mut single = Vec::with_capacity(1);
                expand_entries_into(
                    std::slice::from_ref(entry),
                    scope_name,
                    section_key,
                    placement,
                    active_prefix,
                    current_source,
                    fieldsets,
                    blocks,
                    active_fieldsets,
                    active_blocks,
                    import_depth,
                    nesting_depth,
                    seen_handles,
                    &mut single,
                )?;
                for rf in single {
                    if enforce_form_safe {
                        validate_form_safe_field(scope_name, &rf.field, 0)?;
                    }
                    out.push(ResolvedLayoutItem::Field(rf));
                }
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn expand_entries_into(
    entries: &[BlueprintFieldEntry],
    scope_name: &str,
    section_key: &str,
    placement: SectionPlacement,
    active_prefix: &str,
    current_source: &str,
    fieldsets: &HashMap<String, Arc<Fieldset>>,
    blocks: &HashMap<String, Arc<Blueprint>>,
    active_fieldsets: &mut Vec<String>,
    active_blocks: &mut Vec<String>,
    import_depth: usize,
    nesting_depth: usize,
    seen_handles: &mut HashMap<String, String>,
    out: &mut Vec<ResolvedField>,
) -> Result<(), BlueprintError> {
    for entry in entries {
        match entry {
            BlueprintFieldEntry::Import { import, prefix } => {
                validate_handle("fieldset", import)?;
                let seg = match prefix.as_deref() {
                    None | Some("") => "",
                    Some(p) => {
                        validate_prefix(p)?;
                        p
                    }
                };

                if let Some(pos) = active_fieldsets.iter().position(|h| h == import) {
                    let mut cycle = active_fieldsets[pos..].to_vec();
                    cycle.push(import.clone());
                    return Err(BlueprintError::CircularFieldsetImport { cycle });
                }

                let next_import_depth = import_depth + 1;
                if next_import_depth > MAX_IMPORT_DEPTH {
                    return Err(BlueprintError::MaxNestingDepthExceeded {
                        kind: "fieldset import",
                        max_depth: MAX_IMPORT_DEPTH,
                        context: scope_name.to_owned(),
                    });
                }

                let fieldset =
                    fieldsets
                        .get(import)
                        .ok_or_else(|| BlueprintError::MissingFieldset {
                            handle: import.clone(),
                            referenced_by: scope_name.to_owned(),
                        })?;

                let next_prefix = format!("{active_prefix}{seg}");
                let import_source = if next_prefix.is_empty() {
                    format!("section '{section_key}' (import '{import}')")
                } else {
                    format!(
                        "section '{section_key}' (import '{import}' with prefix '{next_prefix}')"
                    )
                };

                active_fieldsets.push(import.clone());
                let res = expand_entries_into(
                    &fieldset.fields,
                    scope_name,
                    section_key,
                    placement,
                    &next_prefix,
                    &import_source,
                    fieldsets,
                    blocks,
                    active_fieldsets,
                    active_blocks,
                    next_import_depth,
                    nesting_depth,
                    seen_handles,
                    out,
                );
                active_fieldsets.pop();
                res?;
            }

            BlueprintFieldEntry::Presentation(item) => {
                validate_presentation_item(item)?;
            }

            BlueprintFieldEntry::Inline(field_def) => {
                validate_field_definition(field_def, nesting_depth)?;

                let mut field = field_def.clone();
                if !active_prefix.is_empty() {
                    field.handle = format!("{active_prefix}{}", field.handle);
                    field.show_when = field
                        .show_when
                        .as_ref()
                        .map(|cond| cond.with_prefix(active_prefix));
                    field.hide_when = field
                        .hide_when
                        .as_ref()
                        .map(|cond| cond.with_prefix(active_prefix));
                }

                if let Some(first_source) = seen_handles.get(&field.handle) {
                    return Err(BlueprintError::DuplicateFieldHandle {
                        blueprint: scope_name.to_owned(),
                        handle: field.handle.clone(),
                        first_source: first_source.clone(),
                        second_source: current_source.to_owned(),
                    });
                }
                seen_handles.insert(field.handle.clone(), current_source.to_owned());

                match field.field_type {
                    FieldType::Group => {
                        let next_depth = nesting_depth + 1;
                        if next_depth > MAX_NESTING_DEPTH {
                            return Err(BlueprintError::MaxNestingDepthExceeded {
                                kind: "schema container",
                                max_depth: MAX_NESTING_DEPTH,
                                context: format!("{scope_name}.{}", field.handle),
                            });
                        }

                        let raw_children = parse_group_entries(&field.handle, &field.config)?;
                        let group_scope = format!("{scope_name}.{}", field.handle);
                        let mut resolved_children = Vec::new();
                        let mut child_seen_handles = HashMap::new();
                        // Group children always start in a fresh empty local prefix `""`.
                        expand_entries_into(
                            &raw_children,
                            &group_scope,
                            &field.handle,
                            placement,
                            "",
                            &format!("group '{}' (inline)", field.handle),
                            fieldsets,
                            blocks,
                            active_fieldsets,
                            active_blocks,
                            import_depth,
                            next_depth,
                            &mut child_seen_handles,
                            &mut resolved_children,
                        )?;

                        if field.config.contains_key("fields") || !resolved_children.is_empty() {
                            let child_defs: Vec<FieldDefinition> =
                                resolved_children.into_iter().map(|rf| rf.field).collect();
                            let serialized = serde_json::to_value(&child_defs).map_err(|err| {
                                BlueprintError::InvalidFieldConfig {
                                    handle: field.handle.clone(),
                                    message: format!(
                                        "failed to serialize resolved group fields: {err}"
                                    ),
                                }
                            })?;
                            field.config.insert("fields".to_owned(), serialized);
                        }
                    }

                    FieldType::Replicator => {
                        if let Some(block_handles) =
                            extract_handle_list(&field.handle, &field.config, "blocks")?
                        {
                            validate_block_references(
                                scope_name,
                                &block_handles,
                                fieldsets,
                                blocks,
                                active_fieldsets,
                                active_blocks,
                                import_depth,
                                nesting_depth,
                            )?;
                        }
                    }

                    FieldType::Aesop => {
                        if let Some(set_handles) =
                            extract_handle_list(&field.handle, &field.config, "sets")?
                        {
                            validate_block_references(
                                scope_name,
                                &set_handles,
                                fieldsets,
                                blocks,
                                active_fieldsets,
                                active_blocks,
                                import_depth,
                                nesting_depth,
                            )?;
                        }
                    }

                    _ => {}
                }

                out.push(ResolvedField {
                    section: section_key.to_owned(),
                    placement,
                    field,
                    source: current_source.to_owned(),
                });
            }
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn validate_block_references(
    referenced_by: &str,
    block_handles: &[String],
    fieldsets: &HashMap<String, Arc<Fieldset>>,
    blocks: &HashMap<String, Arc<Blueprint>>,
    active_fieldsets: &mut Vec<String>,
    active_blocks: &mut Vec<String>,
    import_depth: usize,
    nesting_depth: usize,
) -> Result<(), BlueprintError> {
    let next_depth = nesting_depth + 1;
    if next_depth > MAX_NESTING_DEPTH {
        return Err(BlueprintError::MaxNestingDepthExceeded {
            kind: "schema container",
            max_depth: MAX_NESTING_DEPTH,
            context: referenced_by.to_owned(),
        });
    }

    for block_handle in block_handles {
        validate_handle("block", block_handle)?;
        if let Some(pos) = active_blocks.iter().position(|b| b == block_handle) {
            let mut cycle = active_blocks[pos..].to_vec();
            cycle.push(block_handle.clone());
            return Err(BlueprintError::CircularBlockReference { cycle });
        }

        let block = blocks
            .get(block_handle)
            .ok_or_else(|| BlueprintError::MissingBlock {
                handle: block_handle.clone(),
                referenced_by: referenced_by.to_owned(),
            })?;

        active_blocks.push(block_handle.clone());
        let res = block.resolve_fields_inner(
            fieldsets,
            blocks,
            active_fieldsets,
            active_blocks,
            import_depth,
            next_depth,
        );
        active_blocks.pop();
        res?;
    }

    Ok(())
}

/// In-memory registry of all validated Blueprints, Fieldsets, and Global Blocks loaded from disk.
#[derive(Debug, Default, Clone)]
pub struct BlueprintRegistry {
    /// Blueprints keyed by canonical key (e.g. `"collections/articles/article"`, `"globals/site"`).
    pub blueprints: HashMap<String, Arc<Blueprint>>,
    /// Reusable Fieldsets keyed by handle (e.g. `"seo"`, `"social_meta"`).
    pub fieldsets: HashMap<String, Arc<Fieldset>>,
    /// Global Blocks keyed by handle (e.g. `"hero"`, `"callout"`).
    pub blocks: HashMap<String, Arc<Blueprint>>,
}

impl BlueprintRegistry {
    /// Scans `blueprints/**/*.yaml`, `fieldsets/*.yaml`, and `blocks/*.yaml` under `root`.
    ///
    /// - Resolves every directory and file through [`SafePath::resolve`] to prevent traversal and
    ///   symlink escapes.
    /// - Reads files with a hard [`MAX_SCHEMA_YAML_BYTES`] cap before parsing under
    ///   [`schema_yaml_options()`].
    /// - Missing `blueprints/`, `fieldsets/`, or `blocks/` subdirectories are treated as empty.
    /// - Derives `namespace` from relative directory paths when omitted in YAML.
    /// - Rejects duplicate keys across files and runs full cross-reference & cycle validation across
    ///   all loaded fieldsets (including unreferenced standalone fieldsets), blocks, and blueprints.
    pub fn load_from_disk(root: &Path) -> Result<Self, BlueprintError> {
        let mut fieldsets: HashMap<String, Arc<Fieldset>> = HashMap::new();
        let mut blocks: HashMap<String, Arc<Blueprint>> = HashMap::new();
        let mut blueprints: HashMap<String, Arc<Blueprint>> = HashMap::new();

        // 1. Load fieldsets/*.yaml
        for (_rel, safe_path) in collect_yaml_files(root, "fieldsets", false)? {
            let content = read_capped_utf8(safe_path.as_path(), MAX_SCHEMA_YAML_BYTES)?;
            let fieldset = parse_fieldset_with_path(&content, safe_path.as_path())?;
            if fieldsets.contains_key(&fieldset.handle) {
                return Err(BlueprintError::DuplicateKey {
                    kind: "fieldset",
                    key: fieldset.handle,
                    path: safe_path.into_path_buf(),
                });
            }
            fieldsets.insert(fieldset.handle.clone(), Arc::new(fieldset));
        }

        // 2. Load blocks/*.yaml
        for (_rel, safe_path) in collect_yaml_files(root, "blocks", false)? {
            let content = read_capped_utf8(safe_path.as_path(), MAX_SCHEMA_YAML_BYTES)?;
            let mut block = parse_blueprint_with_path(&content, safe_path.as_path())?;
            if block.namespace.is_empty() {
                block.namespace = "blocks".to_owned();
            } else if block.namespace != "blocks" {
                return Err(BlueprintError::InvalidHandle {
                    kind: "block namespace",
                    value: block.namespace,
                });
            }
            if blocks.contains_key(&block.handle) {
                return Err(BlueprintError::DuplicateKey {
                    kind: "block",
                    key: block.handle,
                    path: safe_path.into_path_buf(),
                });
            }
            blocks.insert(block.handle.clone(), Arc::new(block));
        }

        // 3. Load blueprints/**/*.yaml
        for (rel_posix, safe_path) in collect_yaml_files(root, "blueprints", true)? {
            let content = read_capped_utf8(safe_path.as_path(), MAX_SCHEMA_YAML_BYTES)?;
            let mut bp = parse_blueprint_with_path(&content, safe_path.as_path())?;
            if bp.namespace.is_empty() {
                bp.namespace = derive_blueprint_namespace(&rel_posix);
                validate_namespace(&bp.namespace)?;
            }
            let key = bp.key();
            if blueprints.contains_key(&key) {
                return Err(BlueprintError::DuplicateKey {
                    kind: "blueprint",
                    key,
                    path: safe_path.into_path_buf(),
                });
            }
            blueprints.insert(key, Arc::new(bp));
        }

        // 4. Full deterministic validation across standalone fieldsets, blocks, and blueprints.
        let mut fieldset_keys: Vec<&String> = fieldsets.keys().collect();
        fieldset_keys.sort();
        for key in fieldset_keys {
            let fs = &fieldsets[key];
            validate_standalone_fieldset(fs, &fieldsets, &blocks)?;
        }

        let mut block_keys: Vec<&String> = blocks.keys().collect();
        block_keys.sort();
        for key in block_keys {
            let block = &blocks[key];
            let mut active_fieldsets = Vec::new();
            let mut active_blocks = vec![block.handle.clone()];
            block.resolve_fields_inner(
                &fieldsets,
                &blocks,
                &mut active_fieldsets,
                &mut active_blocks,
                0,
                0,
            )?;
        }

        let mut blueprint_keys: Vec<&String> = blueprints.keys().collect();
        blueprint_keys.sort();
        for key in blueprint_keys {
            let bp = &blueprints[key];
            bp.resolve_fields(&fieldsets, &blocks)?;
        }

        Ok(Self {
            blueprints,
            fieldsets,
            blocks,
        })
    }

    /// Looks up a registered [`Blueprint`] by canonical key (e.g. `"collections/articles/article"`).
    #[must_use]
    pub fn get_blueprint(&self, key: &str) -> Option<&Arc<Blueprint>> {
        self.blueprints.get(key)
    }

    /// Looks up a registered [`Fieldset`] by handle (e.g. `"seo"`).
    #[must_use]
    pub fn get_fieldset(&self, handle: &str) -> Option<&Arc<Fieldset>> {
        self.fieldsets.get(handle)
    }

    /// Looks up a registered global block [`Blueprint`] by handle (e.g. `"hero"`).
    #[must_use]
    pub fn get_block(&self, handle: &str) -> Option<&Arc<Blueprint>> {
        self.blocks.get(handle)
    }
}

fn validate_standalone_fieldset(
    fieldset: &Fieldset,
    fieldsets: &HashMap<String, Arc<Fieldset>>,
    blocks: &HashMap<String, Arc<Blueprint>>,
) -> Result<(), BlueprintError> {
    fieldset.validate_syntax()?;
    let mut active_fieldsets = vec![fieldset.handle.clone()];
    let mut active_blocks = Vec::new();
    let mut seen_handles = HashMap::new();
    let mut resolved = Vec::new();
    let scope_name = format!("fieldset '{}'", fieldset.handle);
    let source = format!("fieldset '{}' (inline)", fieldset.handle);
    expand_entries_into(
        &fieldset.fields,
        &scope_name,
        &fieldset.handle,
        SectionPlacement::Main,
        "",
        &source,
        fieldsets,
        blocks,
        &mut active_fieldsets,
        &mut active_blocks,
        0,
        0,
        &mut seen_handles,
        &mut resolved,
    )
}

fn collect_yaml_files(
    root: &Path,
    dir_rel: &str,
    recursive: bool,
) -> Result<Vec<(String, SafePath)>, BlueprintError> {
    let dir_safe = SafePath::resolve(root, dir_rel)?;
    match std::fs::metadata(dir_safe.as_path()) {
        Ok(meta) => {
            if !meta.is_dir() {
                return Err(BlueprintError::InvalidDirectory {
                    path: dir_safe.into_path_buf(),
                    message: "expected a directory".to_owned(),
                });
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Vec::new());
        }
        Err(source) => {
            return Err(BlueprintError::Io {
                path: dir_safe.into_path_buf(),
                source,
            });
        }
    }

    let mut out = Vec::new();
    let mut visited_dirs = HashSet::new();
    visited_dirs.insert(dir_safe.as_path().to_path_buf());
    walk_yaml_dir(
        root,
        dir_rel,
        dir_safe.as_path(),
        recursive,
        &mut visited_dirs,
        &mut out,
    )?;
    Ok(out)
}

fn walk_yaml_dir(
    root: &Path,
    dir_rel: &str,
    dir_abs: &Path,
    recursive: bool,
    visited_dirs: &mut HashSet<PathBuf>,
    out: &mut Vec<(String, SafePath)>,
) -> Result<(), BlueprintError> {
    let mut names = Vec::new();
    let read_dir = std::fs::read_dir(dir_abs).map_err(|source| BlueprintError::Io {
        path: dir_abs.to_path_buf(),
        source,
    })?;
    for entry_res in read_dir {
        let entry = entry_res.map_err(|source| BlueprintError::Io {
            path: dir_abs.to_path_buf(),
            source,
        })?;
        let os_name = entry.file_name();
        let Some(name) = os_name.to_str() else {
            return Err(BlueprintError::InvalidDirectory {
                path: entry.path(),
                message: "schema filename must be valid UTF-8".to_owned(),
            });
        };
        names.push(name.to_owned());
    }
    names.sort();

    for name in names {
        let rel_posix = format!("{dir_rel}/{name}");
        // Validate every single directory entry through SafePath so escaping symlinks fail loudly.
        let safe = SafePath::resolve(root, &rel_posix)?;
        let meta = match std::fs::metadata(safe.as_path()) {
            Ok(meta) => meta,
            Err(source) => {
                if name.ends_with(".yaml") || recursive {
                    return Err(BlueprintError::Io {
                        path: safe.into_path_buf(),
                        source,
                    });
                }
                continue;
            }
        };

        if meta.is_dir() {
            if recursive && visited_dirs.insert(safe.as_path().to_path_buf()) {
                walk_yaml_dir(root, &rel_posix, safe.as_path(), true, visited_dirs, out)?;
            }
        } else if name.ends_with(".yaml") {
            out.push((rel_posix, safe));
        }
    }

    Ok(())
}

fn read_capped_utf8(path: &Path, max_bytes: usize) -> Result<String, BlueprintError> {
    let file = File::open(path).map_err(|source| BlueprintError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let limit = (max_bytes as u64).saturating_add(1);
    let mut buf = Vec::new();
    file.take(limit)
        .read_to_end(&mut buf)
        .map_err(|source| BlueprintError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    if buf.len() > max_bytes {
        return Err(BlueprintError::FileTooLarge {
            path: Some(path.to_path_buf()),
            size: buf.len(),
            limit: max_bytes,
        });
    }
    String::from_utf8(buf).map_err(|err| BlueprintError::Io {
        path: path.to_path_buf(),
        source: std::io::Error::new(std::io::ErrorKind::InvalidData, err),
    })
}

fn parse_blueprint_with_path(yaml: &str, path: &Path) -> Result<Blueprint, BlueprintError> {
    let cleaned = yaml.strip_prefix('\u{FEFF}').unwrap_or(yaml);
    let bp: Blueprint = serde_saphyr::from_str_with_options(cleaned, schema_yaml_options())
        .map_err(|source| BlueprintError::YamlParse {
            path: Some(path.to_path_buf()),
            source: Box::new(source),
        })?;
    bp.validate_syntax()?;
    Ok(bp)
}

fn parse_fieldset_with_path(yaml: &str, path: &Path) -> Result<Fieldset, BlueprintError> {
    let cleaned = yaml.strip_prefix('\u{FEFF}').unwrap_or(yaml);
    let fs: Fieldset = serde_saphyr::from_str_with_options(cleaned, schema_yaml_options())
        .map_err(|source| BlueprintError::YamlParse {
            path: Some(path.to_path_buf()),
            source: Box::new(source),
        })?;
    fs.validate_syntax()?;
    Ok(fs)
}

fn derive_blueprint_namespace(rel_posix: &str) -> String {
    let stripped = rel_posix.strip_prefix("blueprints/").unwrap_or(rel_posix);
    match stripped.rsplit_once('/') {
        Some((parent, _file)) => parent.to_owned(),
        None => String::new(),
    }
}

/// Coerces a Tier-1 [`FieldValue`] against a [`FieldDefinition`] into its strongly-typed Tier-2
/// representation per R1.1 §4.2.
pub fn coerce_value_for_field(
    raw: FieldValue,
    field: &FieldDefinition,
    fieldsets: &HashMap<String, Arc<Fieldset>>,
    blocks: &HashMap<String, Arc<Blueprint>>,
    options: CoercionOptions,
) -> Result<FieldValue, Vec<CoercionError>> {
    let field_path = format!("data.{}", field.handle);
    let spec = field
        .to_coercion_spec(fieldsets, blocks)
        .map_err(|err| vec![schema_coercion_error(&field_path, &err)])?;
    coerce_value_with_spec(raw, &spec, &field_path, options)
}

/// Decodes a `serde_json::Value` into Tier-1 [`FieldValue`] and immediately coerces it against a
/// [`FieldDefinition`] per R1.1 §4.2.
pub fn from_json_with_field(
    value: &Value,
    field: &FieldDefinition,
    fieldsets: &HashMap<String, Arc<Fieldset>>,
    blocks: &HashMap<String, Arc<Blueprint>>,
    options: CoercionOptions,
) -> Result<FieldValue, Vec<CoercionError>> {
    let field_path = format!("data.{}", field.handle);
    let spec = field
        .to_coercion_spec(fieldsets, blocks)
        .map_err(|err| vec![schema_coercion_error(&field_path, &err)])?;
    from_json_with_spec(value, &spec, &field_path, options)
}

/// Coerces all Blueprint-declared keys in `raw` into Tier-2 [`FieldValue`]s while preserving
/// unknown keys in lossless Tier-1 form in exact insertion order per R1.1 §4.2.
#[must_use]
pub fn coerce_data_for_blueprint(
    raw: IndexMap<String, Value>,
    blueprint: &Blueprint,
    fieldsets: &HashMap<String, Arc<Fieldset>>,
    blocks: &HashMap<String, Arc<Blueprint>>,
    options: CoercionOptions,
) -> (IndexMap<String, FieldValue>, Vec<CoercionError>) {
    let resolved = match blueprint.resolve_fields(fieldsets, blocks) {
        Ok(fields) => fields,
        Err(err) => {
            let (tier1_map, mut errors) =
                coerce_map_with_specs(raw, &IndexMap::new(), "data", options);
            errors.insert(0, schema_coercion_error("data", &err));
            return (tier1_map, errors);
        }
    };

    let mut specs = IndexMap::with_capacity(resolved.len());
    let mut schema_errors = Vec::new();
    for rf in resolved {
        let field_path = format!("data.{}", rf.field.handle);
        match rf.field.to_coercion_spec(fieldsets, blocks) {
            Ok(spec) => {
                specs.insert(rf.field.handle, spec);
            }
            Err(err) => {
                schema_errors.push(schema_coercion_error(&field_path, &err));
            }
        }
    }

    let (coerced, mut errors) = coerce_map_with_specs(raw, &specs, "data", options);
    if !schema_errors.is_empty() {
        schema_errors.extend(errors);
        errors = schema_errors;
    }
    (coerced, errors)
}

fn schema_coercion_error(field_path: &str, err: &BlueprintError) -> CoercionError {
    CoercionError {
        field_path: field_path.to_owned(),
        rule: "schema".to_owned(),
        expected: "valid resolved blueprint schema".to_owned(),
        actual: err.to_string(),
        message: format!("Schema resolution failed for '{field_path}': {err}"),
        fix_hint: "Fix the blueprint, fieldset, or block schema definition and retry.".to_owned(),
    }
}

pub(crate) fn validate_handle(kind: &'static str, value: &str) -> Result<(), BlueprintError> {
    if is_valid_snake_ident(value) {
        Ok(())
    } else {
        Err(BlueprintError::InvalidHandle {
            kind,
            value: value.to_owned(),
        })
    }
}

pub(crate) fn validate_prefix(value: &str) -> Result<(), BlueprintError> {
    if is_valid_snake_ident(value) {
        Ok(())
    } else {
        Err(BlueprintError::InvalidPrefix {
            value: value.to_owned(),
        })
    }
}

fn validate_namespace(namespace: &str) -> Result<(), BlueprintError> {
    if namespace.is_empty() {
        return Ok(());
    }
    let valid = namespace.split('/').all(|seg| {
        !seg.is_empty()
            && seg
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
    });
    if valid {
        Ok(())
    } else {
        Err(BlueprintError::InvalidHandle {
            kind: "namespace",
            value: namespace.to_owned(),
        })
    }
}

fn is_valid_snake_ident(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

pub(crate) fn validate_field_entries(
    entries: &[BlueprintFieldEntry],
    nesting_depth: usize,
) -> Result<(), BlueprintError> {
    for entry in entries {
        match entry {
            BlueprintFieldEntry::Import { import, prefix } => {
                validate_handle("fieldset", import)?;
                if let Some(p) = prefix.as_deref()
                    && !p.is_empty()
                {
                    validate_prefix(p)?;
                }
            }
            BlueprintFieldEntry::Presentation(item) => {
                validate_presentation_item(item)?;
            }
            BlueprintFieldEntry::Inline(field) => {
                validate_field_definition(field, nesting_depth)?;
            }
        }
    }
    Ok(())
}

fn validate_presentation_item(item: &PresentationItem) -> Result<(), BlueprintError> {
    if !VALID_FIELD_WIDTHS.contains(&item.width) {
        return Err(BlueprintError::InvalidPresentation {
            message: format!(
                "invalid width {} on '{}' presentation item (expected one of 25, 33, 50, 66, 75, 100)",
                item.width,
                item.presentation.as_str()
            ),
        });
    }
    if let Some(level) = item.level
        && !(2..=4).contains(&level)
    {
        return Err(BlueprintError::InvalidPresentation {
            message: format!(
                "invalid heading level {level} on '{}' presentation item (expected 2, 3, or 4)",
                item.presentation.as_str()
            ),
        });
    }
    if matches!(
        item.presentation,
        PresentationKind::Heading | PresentationKind::Paragraph
    ) && item.text.as_deref().is_none_or(|t| t.trim().is_empty())
    {
        return Err(BlueprintError::InvalidPresentation {
            message: format!(
                "presentation item '{}' requires non-empty 'text'",
                item.presentation.as_str()
            ),
        });
    }
    Ok(())
}

fn validate_form_safe_entries(
    blueprint_key: &str,
    entries: &[BlueprintFieldEntry],
    nesting_depth: usize,
) -> Result<(), BlueprintError> {
    if nesting_depth > MAX_NESTING_DEPTH {
        return Ok(());
    }
    for entry in entries {
        if let BlueprintFieldEntry::Inline(field) = entry {
            validate_form_safe_field(blueprint_key, field, nesting_depth)?;
        }
    }
    Ok(())
}

/// Reserved field handles owned by Stoke's public Forms protocol (cannot be declared as
/// user data fields inside `blueprints/forms/*.yaml`).
pub const RESERVED_FORM_FIELD_HANDLES: [&str; 4] = [
    "_stoke_form_sig",
    "_stoke_redirect",
    "altcha",
    "_captcha_token",
];

/// Returns `true` if `handle` collides with Stoke's reserved public form protocol fields.
#[must_use]
pub fn is_reserved_form_field_handle(handle: &str) -> bool {
    RESERVED_FORM_FIELD_HANDLES.contains(&handle) || handle.starts_with("_stoke_")
}

fn validate_form_safe_field(
    blueprint_key: &str,
    field: &FieldDefinition,
    nesting_depth: usize,
) -> Result<(), BlueprintError> {
    if is_reserved_form_field_handle(&field.handle) {
        return Err(BlueprintError::InvalidFieldConfig {
            handle: field.handle.clone(),
            message: format!(
                "field handle '{}' is reserved by Stoke's form protocol in '{blueprint_key}'",
                field.handle
            ),
        });
    }
    if !field.field_type.is_form_safe() {
        return Err(BlueprintError::DisallowedFormFieldType {
            blueprint: blueprint_key.to_owned(),
            handle: field.handle.clone(),
            field_type: field.field_type,
        });
    }
    if field.field_type == FieldType::Group && nesting_depth < MAX_NESTING_DEPTH {
        let children = parse_group_entries(&field.handle, &field.config)?;
        validate_form_safe_entries(blueprint_key, &children, nesting_depth + 1)?;
    }
    Ok(())
}

/// Validates a strict 24-hour wall-clock time string (`HH:MM` or `HH:MM:SS`).
#[must_use]
pub fn is_valid_wall_clock_time(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    let valid_shape = match bytes.len() {
        5 => bytes[2] == b':' && [0, 1, 3, 4].iter().all(|&i| bytes[i].is_ascii_digit()),
        8 => {
            bytes[2] == b':'
                && bytes[5] == b':'
                && [0, 1, 3, 4, 6, 7].iter().all(|&i| bytes[i].is_ascii_digit())
        }
        _ => false,
    };
    if !valid_shape {
        return false;
    }
    let hh = (bytes[0] - b'0') * 10 + (bytes[1] - b'0');
    let mm = (bytes[3] - b'0') * 10 + (bytes[4] - b'0');
    let ss = if bytes.len() == 8 {
        (bytes[6] - b'0') * 10 + (bytes[7] - b'0')
    } else {
        0
    };
    hh <= 23 && mm <= 59 && ss <= 59
}

/// Validates a phone number string (optional leading `+`, 7–15 ASCII digits, standard separators, <= 32 chars, no control chars).
#[must_use]
pub fn is_valid_phone_number(raw: &str) -> bool {
    if raw.len() > 32 || raw.chars().any(char::is_control) {
        return false;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let rest = trimmed.strip_prefix('+').unwrap_or(trimmed);
    let mut digits = 0usize;
    let mut open_parens = 0i32;
    for ch in rest.chars() {
        if ch.is_ascii_digit() {
            digits += 1;
        } else if ch == '(' {
            open_parens += 1;
        } else if ch == ')' {
            open_parens -= 1;
            if open_parens < 0 {
                return false;
            }
        } else if !matches!(ch, ' ' | '-' | '.') {
            return false;
        }
    }
    open_parens == 0 && (7..=15).contains(&digits)
}

fn validate_field_definition(
    field: &FieldDefinition,
    nesting_depth: usize,
) -> Result<(), BlueprintError> {
    validate_handle("field", &field.handle)?;

    if !VALID_FIELD_WIDTHS.contains(&field.width) {
        return Err(BlueprintError::InvalidWidth {
            handle: field.handle.clone(),
            width: field.width,
        });
    }

    let mut min_length: Option<usize> = None;
    let mut max_length: Option<usize> = None;
    let mut min_num: Option<f64> = None;
    let mut max_num: Option<f64> = None;
    let mut min_items: Option<u64> = None;
    let mut max_items: Option<u64> = None;

    for rule in &field.validate {
        match rule {
            ValidationRule::Regex { pattern, .. } => {
                if let Err(err) = regex::RegexBuilder::new(pattern)
                    .size_limit(1 << 20)
                    .dfa_size_limit(1 << 20)
                    .build()
                {
                    return Err(BlueprintError::InvalidRegex {
                        handle: field.handle.clone(),
                        pattern: pattern.clone(),
                        message: err.to_string(),
                    });
                }
            }
            ValidationRule::Accepted => {
                if field.field_type != FieldType::Toggle {
                    return Err(BlueprintError::InvalidFieldConfig {
                        handle: field.handle.clone(),
                        message: "validation rule 'accepted' is only valid on 'toggle' fields"
                            .to_owned(),
                    });
                }
            }
            ValidationRule::MinLength { value } => {
                min_length = Some(min_length.map_or(*value, |prev| prev.max(*value)));
            }
            ValidationRule::MaxLength { value } => {
                max_length = Some(max_length.map_or(*value, |prev| prev.min(*value)));
            }
            ValidationRule::Min { value } => {
                if !value.is_finite() {
                    return Err(BlueprintError::InvalidFieldConfig {
                        handle: field.handle.clone(),
                        message: "numeric validation bound must be finite".to_owned(),
                    });
                }
                min_num = Some(min_num.map_or(*value, |prev| prev.max(*value)));
            }
            ValidationRule::Max { value } => {
                if !value.is_finite() {
                    return Err(BlueprintError::InvalidFieldConfig {
                        handle: field.handle.clone(),
                        message: "numeric validation bound must be finite".to_owned(),
                    });
                }
                max_num = Some(max_num.map_or(*value, |prev| prev.min(*value)));
            }
            ValidationRule::MinItems { value } => {
                let v = *value as u64;
                min_items = Some(min_items.map_or(v, |prev| prev.max(v)));
            }
            ValidationRule::MaxItems { value } => {
                let v = *value as u64;
                max_items = Some(max_items.map_or(v, |prev| prev.min(v)));
            }
            _ => {}
        }
    }

    if let (Some(min), Some(max)) = (min_length, max_length)
        && min > max
    {
        return Err(BlueprintError::InvalidFieldConfig {
            handle: field.handle.clone(),
            message: format!("min_length ({min}) cannot exceed max_length ({max})"),
        });
    }
    if let (Some(min), Some(max)) = (min_num, max_num)
        && min > max
    {
        return Err(BlueprintError::InvalidFieldConfig {
            handle: field.handle.clone(),
            message: format!("min ({min}) cannot exceed max ({max})"),
        });
    }

    match field.field_type {
        FieldType::Group => {
            if nesting_depth + 1 > MAX_NESTING_DEPTH {
                return Err(BlueprintError::MaxNestingDepthExceeded {
                    kind: "schema container",
                    max_depth: MAX_NESTING_DEPTH,
                    context: field.handle.clone(),
                });
            }
            let children = parse_group_entries(&field.handle, &field.config)?;
            validate_field_entries(&children, nesting_depth + 1)?;
        }
        FieldType::Replicator => {
            let _ = extract_handle_list(&field.handle, &field.config, "blocks")?;
        }
        FieldType::Aesop => {
            let _ = extract_handle_list(&field.handle, &field.config, "sets")?;
            if let Some(v) = field.config.get("allow_markdown_input")
                && !v.is_boolean()
            {
                return Err(BlueprintError::InvalidFieldConfig {
                    handle: field.handle.clone(),
                    message: "'allow_markdown_input' must be a boolean".to_owned(),
                });
            }
        }
        FieldType::Number => {
            if let Some(v) = field.config.get("integer")
                && !v.is_boolean()
            {
                return Err(BlueprintError::InvalidFieldConfig {
                    handle: field.handle.clone(),
                    message: "'integer' must be a boolean".to_owned(),
                });
            }
        }
        FieldType::Date => {
            if let Some(v) = field.config.get("time_enabled")
                && !v.is_boolean()
            {
                return Err(BlueprintError::InvalidFieldConfig {
                    handle: field.handle.clone(),
                    message: "'time_enabled' must be a boolean".to_owned(),
                });
            }
        }
        FieldType::Time => {
            if let Some(v) = field.config.get("format")
                && !matches!(v.as_str(), Some("12h" | "24h"))
            {
                return Err(BlueprintError::InvalidFieldConfig {
                    handle: field.handle.clone(),
                    message: "'format' must be \"12h\" or \"24h\"".to_owned(),
                });
            }
            for bound_key in ["min_time", "max_time"] {
                if let Some(v) = field.config.get(bound_key)
                    && !v.as_str().is_some_and(is_valid_wall_clock_time)
                {
                    return Err(BlueprintError::InvalidFieldConfig {
                        handle: field.handle.clone(),
                        message: format!("'{bound_key}' must be a valid HH:MM or HH:MM:SS time"),
                    });
                }
            }
            if let (Some(min_t), Some(max_t)) = (
                field.config.get("min_time").and_then(Value::as_str),
                field.config.get("max_time").and_then(Value::as_str),
            ) {
                let norm = |t: &str| {
                    if t.len() == 5 {
                        format!("{t}:00")
                    } else {
                        t.to_owned()
                    }
                };
                if norm(min_t) > norm(max_t) {
                    return Err(BlueprintError::InvalidFieldConfig {
                        handle: field.handle.clone(),
                        message: format!("'min_time' ({min_t}) cannot be later than 'max_time' ({max_t})"),
                    });
                }
            }
            if let Some(v) = field.config.get("step_minutes")
                && !v.as_u64().is_some_and(|n| (1..=60).contains(&n))
            {
                return Err(BlueprintError::InvalidFieldConfig {
                    handle: field.handle.clone(),
                    message: "'step_minutes' must be an integer between 1 and 60".to_owned(),
                });
            }
        }
        FieldType::File => {
            if let Some(v) = field.config.get("multiple")
                && !v.is_boolean()
            {
                return Err(BlueprintError::InvalidFieldConfig {
                    handle: field.handle.clone(),
                    message: "'multiple' must be a boolean".to_owned(),
                });
            }
            if let Some(v) = field.config.get("max_files") {
                let Some(n) = v.as_u64().filter(|&n| (1..=20).contains(&n)) else {
                    return Err(BlueprintError::InvalidFieldConfig {
                        handle: field.handle.clone(),
                        message: "'max_files' must be an integer between 1 and 20".to_owned(),
                    });
                };
                max_items = Some(max_items.map_or(n, |prev| prev.min(n)));
            }
            if let Some(v) = field.config.get("max_items") {
                let Some(n) = v.as_u64().filter(|&n| (1..=20).contains(&n)) else {
                    return Err(BlueprintError::InvalidFieldConfig {
                        handle: field.handle.clone(),
                        message: "'max_items' on file fields must be an integer between 1 and 20"
                            .to_owned(),
                    });
                };
                max_items = Some(max_items.map_or(n, |prev| prev.min(n)));
            }
            if let Some(v) = field.config.get("min_items") {
                let Some(n) = v.as_u64().filter(|&n| n <= 20) else {
                    return Err(BlueprintError::InvalidFieldConfig {
                        handle: field.handle.clone(),
                        message: "'min_items' on file fields must be an integer between 0 and 20"
                            .to_owned(),
                    });
                };
                min_items = Some(min_items.map_or(n, |prev| prev.max(n)));
            }
            if let Some(v) = field.config.get("max_size_mb")
                && !v.as_u64().is_some_and(|n| (1..=50).contains(&n))
            {
                return Err(BlueprintError::InvalidFieldConfig {
                    handle: field.handle.clone(),
                    message: "'max_size_mb' must be an integer between 1 and 50".to_owned(),
                });
            }
            for list_key in ["allowed_extensions", "allowed_mimes"] {
                if let Some(v) = field.config.get(list_key) {
                    let Some(arr) = v.as_array() else {
                        return Err(BlueprintError::InvalidFieldConfig {
                            handle: field.handle.clone(),
                            message: format!("'{list_key}' must be an array of non-empty strings"),
                        });
                    };
                    if !arr
                        .iter()
                        .all(|item| item.as_str().is_some_and(|s| !s.trim().is_empty()))
                    {
                        return Err(BlueprintError::InvalidFieldConfig {
                            handle: field.handle.clone(),
                            message: format!("'{list_key}' must contain only non-empty strings"),
                        });
                    }
                }
            }
            if let Some(v) = field.config.get("storage_mode")
                && !matches!(v.as_str(), Some("private" | "ephemeral_email_only"))
            {
                return Err(BlueprintError::InvalidFieldConfig {
                    handle: field.handle.clone(),
                    message: "'storage_mode' must be \"private\" or \"ephemeral_email_only\""
                        .to_owned(),
                });
            }
        }
        FieldType::Select | FieldType::Asset | FieldType::Entries | FieldType::Terms => {
            if let Some(v) = field.config.get("multiple")
                && !v.is_boolean()
            {
                return Err(BlueprintError::InvalidFieldConfig {
                    handle: field.handle.clone(),
                    message: "'multiple' must be a boolean".to_owned(),
                });
            }
            if let Some(v) = field.config.get("max_items") {
                let Some(n) = v.as_u64() else {
                    return Err(BlueprintError::InvalidFieldConfig {
                        handle: field.handle.clone(),
                        message: "'max_items' must be a non-negative integer".to_owned(),
                    });
                };
                max_items = Some(max_items.map_or(n, |prev| prev.min(n)));
            }
            if let Some(v) = field.config.get("min_items") {
                let Some(n) = v.as_u64() else {
                    return Err(BlueprintError::InvalidFieldConfig {
                        handle: field.handle.clone(),
                        message: "'min_items' must be a non-negative integer".to_owned(),
                    });
                };
                min_items = Some(min_items.map_or(n, |prev| prev.max(n)));
            }
        }
        _ => {}
    }

    if let (Some(min), Some(max)) = (min_items, max_items)
        && min > max
    {
        return Err(BlueprintError::InvalidFieldConfig {
            handle: field.handle.clone(),
            message: format!("min_items ({min}) cannot exceed max_items ({max})"),
        });
    }

    Ok(())
}

fn parse_group_entries(
    handle: &str,
    config: &IndexMap<String, Value>,
) -> Result<Vec<BlueprintFieldEntry>, BlueprintError> {
    let Some(raw) = config.get("fields") else {
        return Ok(Vec::new());
    };
    serde_json::from_value::<Vec<BlueprintFieldEntry>>(raw.clone()).map_err(|err| {
        BlueprintError::InvalidFieldConfig {
            handle: handle.to_owned(),
            message: format!("invalid group 'fields' definition: {err}"),
        }
    })
}

fn extract_handle_list(
    field_handle: &str,
    config: &IndexMap<String, Value>,
    key: &str,
) -> Result<Option<Vec<String>>, BlueprintError> {
    let Some(raw) = config.get(key) else {
        return Ok(None);
    };
    let Some(arr) = raw.as_array() else {
        return Err(BlueprintError::InvalidFieldConfig {
            handle: field_handle.to_owned(),
            message: format!("config.{key} must be an array of block handles"),
        });
    };

    let mut handles = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(s) = item.as_str() else {
            return Err(BlueprintError::InvalidFieldConfig {
                handle: field_handle.to_owned(),
                message: format!("config.{key} entries must be strings"),
            });
        };
        validate_handle("block", s)?;
        handles.push(s.to_owned());
    }
    Ok(Some(handles))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    use chrono::{NaiveDate, TimeZone, Utc};
    use serde_json::json;
    use tempfile::TempDir;

    use crate::schema::field_value::{AesopNode, ReplicatorBlock};

    fn write_file(root: &Path, rel: &str, contents: &str) {
        let full = root.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(full, contents).unwrap();
    }

    fn write_fixture_a(root: &Path) {
        write_file(
            root,
            "fieldsets/social_meta.yaml",
            r#"
handle: social_meta
title: Social Share Metadata
fields:
  - handle: share_image
    display: Share Image
    type: asset
    config:
      disk: public
      folder: og
    validate:
      - rule: allowed_mime_types
        types: ["image/jpeg", "image/png", "image/webp"]
  - handle: share_title
    display: Share Title
    type: text
    localizable: true
    show_when:
      truthy:
        field: share_image
"#,
        );

        write_file(
            root,
            "fieldsets/seo.yaml",
            r#"
handle: seo
title: SEO Settings
fields:
  - handle: title
    display: Meta Title
    type: text
    localizable: true
    validate:
      - rule: max_length
        value: 60
  - handle: description
    display: Meta Description
    type: textarea
    localizable: true
    validate:
      - rule: max_length
        value: 160
  - handle: noindex
    display: Exclude from Search Engines
    type: toggle
    default: false
  - handle: canonical_url
    display: Canonical URL
    type: text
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
        );

        write_file(
            root,
            "blocks/hero.yaml",
            r##"
handle: hero
namespace: blocks
title: Hero Banner
icon: sparkles
color: "#C84E1D"
sections:
  main:
    display: Hero
    fields:
      - handle: headline
        display: Headline
        type: text
        required: true
        localizable: true
      - handle: cta_url
        display: CTA URL
        type: text
        required: true
        show_when:
          truthy:
            field: cta_label
        validate:
          - rule: url
      - handle: cta_label
        display: CTA Label
        type: text
        localizable: true
"##,
        );

        write_file(
            root,
            "blocks/callout.yaml",
            r#"
handle: callout
namespace: blocks
title: Callout Notice
sections:
  main:
    display: Callout
    fields:
      - handle: tone
        display: Tone
        type: select
        required: true
        default: info
        config:
          options: ["info", "warning", "tip"]
      - handle: body
        display: Callout Body
        type: markdown
        required: true
"#,
        );

        // Article blueprint with all 20 FieldTypes and all ValidationRules.
        write_file(
            root,
            "blueprints/collections/articles/article.yaml",
            r##"
handle: article
namespace: collections/articles
title: Article
description: Long-form technical article covering all 20 Stoke fieldtypes.
icon: file-text
color: "#4F46E5"
sections:
  main:
    display: Content
    placement: main
    fields:
      - handle: title
        display: Title
        type: text
        required: true
        localizable: true
        validate:
          - rule: required
          - rule: min_length
            value: 3
          - rule: max_length
            value: 120
      - handle: slug
        display: Slug
        type: slug
        required: true
        config:
          from: title
        validate:
          - rule: unique_in_collection
          - rule: regex
            pattern: "^[a-z0-9-]+$"
            message: "Must be lowercase kebab-case."
      - handle: excerpt
        display: Excerpt
        type: textarea
        localizable: true
      - handle: intro_md
        display: Intro Markdown
        type: markdown
        localizable: true
      - handle: content
        display: Rich Body (Aesop)
        type: aesop
        localizable: true
        config:
          sets: ["callout"]
      - handle: blocks
        display: Page Builder Blocks
        type: replicator
        config:
          blocks: ["hero", "callout"]
        validate:
          - rule: max_items
            value: 20
      - handle: code_example
        display: Code Example
        type: code
        config:
          language: rust
      - handle: author_note
        display: Author Card Group
        type: group
        config:
          fields:
            - handle: display_name
              display: Display Name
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
      - handle: category
        display: Category
        type: select
        required: true
        config:
          options: ["engineering", "design", "releases"]
        validate:
          - rule: allowed_values
            values: ["engineering", "design", "releases"]
      - handle: channels
        display: Distribution Channels
        type: checkboxes
        config:
          options: ["web", "rss", "newsletter"]
      - handle: publish_date
        display: Publish Date
        type: date
        config:
          time_enabled: false
      - handle: publish_time
        display: Publish Time
        type: time
        config:
          format: "24h"
          min_time: "08:00"
          max_time: "20:00"
          step_minutes: 15
      - handle: cover_image
        display: Cover Image
        type: asset
        config:
          disk: public
          folder: articles
        validate:
          - rule: allowed_mime_types
            types: ["image/jpeg", "image/png", "image/webp", "image/avif"]
      - handle: press_kit
        display: Press Kit
        type: file
        config:
          max_files: 2
          max_size_mb: 10
          storage_mode: private
          allowed_extensions: ["pdf", "zip"]
      - handle: contact_phone
        display: Contact Phone
        type: text
        validate:
          - rule: phone
      - handle: terms_accepted
        display: Terms Accepted
        type: toggle
        validate:
          - rule: accepted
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
"##,
        );
    }

    #[test]
    fn loads_fixture_a_with_all_18_field_types_and_all_13_validation_rules() {
        let dir = TempDir::new().unwrap();
        write_fixture_a(dir.path());

        let registry = BlueprintRegistry::load_from_disk(dir.path()).unwrap();
        assert_eq!(registry.fieldsets.len(), 2);
        assert_eq!(registry.blocks.len(), 2);
        assert_eq!(registry.blueprints.len(), 1);

        let article = registry
            .get_blueprint("collections/articles/article")
            .unwrap();
        let resolved = article
            .resolve_fields(&registry.fieldsets, &registry.blocks)
            .unwrap();

        // Confirm every one of the 20 FieldType variants appears in resolved fields.
        let seen_types: HashSet<FieldType> = resolved.iter().map(|rf| rf.field.field_type).collect();
        for expected_ty in FieldType::ALL {
            assert!(
                seen_types.contains(&expected_ty),
                "missing FieldType::{expected_ty:?} in Fixture A"
            );
        }

        // Confirm every one of the 13 ValidationRule discriminants appears (including group child).
        let mut rule_names = HashSet::new();
        for rf in &resolved {
            for r in &rf.field.validate {
                rule_names.insert(rule_discriminant(r));
            }
            if rf.field.field_type == FieldType::Group {
                let children = parse_group_entries(&rf.field.handle, &rf.field.config).unwrap();
                for child in children {
                    if let BlueprintFieldEntry::Inline(cf) = child {
                        for r in &cf.validate {
                            rule_names.insert(rule_discriminant(r));
                        }
                    }
                }
            }
        }
        assert_eq!(
            rule_names.len(),
            15,
            "expected all 15 validation rules, found: {rule_names:?}"
        );

        // Verify deterministic recursive prefixed import order in `seo` section.
        let seo_fields: Vec<&ResolvedField> =
            resolved.iter().filter(|rf| rf.section == "seo").collect();
        let seo_handles: Vec<&str> = seo_fields
            .iter()
            .map(|rf| rf.field.handle.as_str())
            .collect();
        assert_eq!(
            seo_handles,
            vec![
                "seo_title",
                "seo_description",
                "seo_noindex",
                "seo_canonical_url",
                "seo_og_share_image",
                "seo_og_share_title",
            ]
        );
        assert!(seo_fields.iter().all(|rf| rf.placement == SectionPlacement::Sidebar));

        // Verify automatic condition prefixing & preservation of `root.featured`.
        let canonical = seo_fields
            .iter()
            .find(|rf| rf.field.handle == "seo_canonical_url")
            .unwrap();
        assert_eq!(
            canonical.field.hide_when,
            Some(ConditionExpr::Equals {
                field: "seo_noindex".into(),
                value: json!(true),
            })
        );
        assert_eq!(
            canonical.field.show_when,
            Some(ConditionExpr::Not(Box::new(ConditionExpr::Equals {
                field: "root.featured".into(),
                value: json!(false),
            })))
        );

        // Verify deeply nested `seo_` + `og_` condition rewrite.
        let share_title = seo_fields
            .iter()
            .find(|rf| rf.field.handle == "seo_og_share_title")
            .unwrap();
        assert_eq!(
            share_title.field.show_when,
            Some(ConditionExpr::Truthy {
                field: "seo_og_share_image".into(),
            })
        );
    }

    fn rule_discriminant(rule: &ValidationRule) -> &'static str {
        match rule {
            ValidationRule::Required => "required",
            ValidationRule::Accepted => "accepted",
            ValidationRule::MinLength { .. } => "min_length",
            ValidationRule::MaxLength { .. } => "max_length",
            ValidationRule::Min { .. } => "min",
            ValidationRule::Max { .. } => "max",
            ValidationRule::Regex { .. } => "regex",
            ValidationRule::Email => "email",
            ValidationRule::Phone => "phone",
            ValidationRule::Url => "url",
            ValidationRule::UniqueInCollection => "unique_in_collection",
            ValidationRule::AllowedValues { .. } => "allowed_values",
            ValidationRule::AllowedMimeTypes { .. } => "allowed_mime_types",
            ValidationRule::MaxItems { .. } => "max_items",
            ValidationRule::MinItems { .. } => "min_items",
        }
    }

    #[test]
    fn form_blueprints_reject_admin_only_field_types_and_preserve_presentation_layout() {
        let valid_form_yaml = r#"
handle: contact
namespace: forms
title: Contact
sections:
  main:
    display: Fields
    fields:
      - presentation: heading
        text: Contact Details
        level: 2
      - handle: email
        display: Email
        type: text
        required: true
        validate:
          - rule: email
      - presentation: divider
      - handle: attachment
        display: Attachment
        type: file
        config:
          max_files: 1
          max_size_mb: 5
          storage_mode: private
      - handle: preferred_time
        display: Preferred Time
        type: time
        config:
          min_time: "09:00"
          max_time: "17:00"
      - handle: consent
        display: Consent
        type: toggle
        validate:
          - rule: accepted
"#;
        let bp = Blueprint::from_yaml_str(valid_form_yaml).expect("valid form blueprint");
        let resolved_fields = bp
            .resolve_fields(&HashMap::new(), &HashMap::new())
            .expect("resolve fields");
        // Presentation items are excluded from data fields.
        assert_eq!(resolved_fields.len(), 4);
        assert_eq!(resolved_fields[0].field.handle, "email");
        assert_eq!(resolved_fields[1].field.handle, "attachment");
        assert_eq!(resolved_fields[2].field.handle, "preferred_time");
        assert_eq!(resolved_fields[3].field.handle, "consent");

        let layout = bp
            .resolve_layout_items(&HashMap::new(), &HashMap::new())
            .expect("resolve layout items");
        assert_eq!(layout.len(), 6);
        assert!(matches!(
            &layout[0],
            ResolvedLayoutItem::Presentation { item, .. } if item.presentation == PresentationKind::Heading
        ));
        assert!(matches!(
            &layout[2],
            ResolvedLayoutItem::Presentation { item, .. } if item.presentation == PresentationKind::Divider
        ));

        for disallowed in [
            "aesop",
            "replicator",
            "entries",
            "terms",
            "asset",
            "slug",
            "code",
            "markdown",
            "link",
        ] {
            let bad_yaml = format!(
                "handle: bad\nnamespace: forms\ntitle: Bad\nsections:\n  main:\n    display: Main\n    fields:\n      - handle: f1\n        display: F1\n        type: {disallowed}\n"
            );
            let err = Blueprint::from_yaml_str(&bad_yaml)
                .expect_err(&format!("disallowed type '{disallowed}' must fail in forms blueprint"));
            assert!(
                matches!(err, BlueprintError::DisallowedFormFieldType { .. }),
                "expected DisallowedFormFieldType for '{disallowed}', got: {err:?}"
            );
        }
    }

    #[test]
    fn rejects_duplicate_resolved_field_handles_across_sections_and_imports() {
        let dir = TempDir::new().unwrap();
        write_file(
            dir.path(),
            "fieldsets/seo.yaml",
            r#"
handle: seo
title: SEO
fields:
  - handle: title
    display: Meta Title
    type: text
"#,
        );
        write_file(
            dir.path(),
            "blueprints/collections/posts/post.yaml",
            r#"
handle: post
namespace: collections/posts
title: Post
sections:
  main:
    display: Main
    fields:
      - handle: seo_title
        display: Inline SEO Title
        type: text
  seo:
    display: SEO
    fields:
      - import: seo
        prefix: seo_
"#,
        );

        let err = BlueprintRegistry::load_from_disk(dir.path()).unwrap_err();
        match err {
            BlueprintError::DuplicateFieldHandle {
                blueprint,
                handle,
                first_source,
                second_source,
            } => {
                assert_eq!(blueprint, "collections/posts/post");
                assert_eq!(handle, "seo_title");
                assert!(first_source.contains("main"));
                assert!(second_source.contains("seo"));
            }
            other => panic!("expected DuplicateFieldHandle, got {other:?}"),
        }
    }

    #[test]
    fn fixture_b_rejects_cycles_and_permits_diamond_dags() {
        // 1. Direct self-import cycle (even when unreferenced by any blueprint).
        let dir1 = TempDir::new().unwrap();
        write_file(
            dir1.path(),
            "fieldsets/self_loop.yaml",
            r#"
handle: self_loop
title: Self Loop
fields:
  - import: self_loop
"#,
        );
        let err1 = BlueprintRegistry::load_from_disk(dir1.path()).unwrap_err();
        assert!(
            matches!(
                err1,
                BlueprintError::CircularFieldsetImport { ref cycle }
                    if cycle == &vec!["self_loop".to_owned(), "self_loop".to_owned()]
            ),
            "unexpected error: {err1:?}"
        );

        // 2. Indirect fieldset cycle: cycle_a -> cycle_b -> cycle_a.
        let dir2 = TempDir::new().unwrap();
        write_file(
            dir2.path(),
            "fieldsets/cycle_a.yaml",
            "handle: cycle_a\ntitle: Cycle A\nfields:\n  - import: cycle_b\n",
        );
        write_file(
            dir2.path(),
            "fieldsets/cycle_b.yaml",
            "handle: cycle_b\ntitle: Cycle B\nfields:\n  - import: cycle_a\n",
        );
        let err2 = BlueprintRegistry::load_from_disk(dir2.path()).unwrap_err();
        assert!(
            matches!(
                err2,
                BlueprintError::CircularFieldsetImport { ref cycle }
                    if cycle == &vec!["cycle_a".to_owned(), "cycle_b".to_owned(), "cycle_a".to_owned()]
            ),
            "unexpected error: {err2:?}"
        );

        // 3. Block-to-block cycle: block_a (replicator) -> block_b (aesop) -> block_a.
        let dir3 = TempDir::new().unwrap();
        write_file(
            dir3.path(),
            "blocks/block_a.yaml",
            r#"
handle: block_a
namespace: blocks
title: Block A
sections:
  main:
    display: Main
    fields:
      - handle: nested
        display: Nested
        type: replicator
        config:
          blocks: ["block_b"]
"#,
        );
        write_file(
            dir3.path(),
            "blocks/block_b.yaml",
            r#"
handle: block_b
namespace: blocks
title: Block B
sections:
  main:
    display: Main
    fields:
      - handle: inner
        display: Inner
        type: aesop
        config:
          sets: ["block_a"]
"#,
        );
        let err3 = BlueprintRegistry::load_from_disk(dir3.path()).unwrap_err();
        assert!(
            matches!(
                err3,
                BlueprintError::CircularBlockReference { ref cycle }
                    if cycle == &vec!["block_a".to_owned(), "block_b".to_owned(), "block_a".to_owned()]
            ),
            "unexpected error: {err3:?}"
        );

        // 4. Valid Diamond DAG MUST succeed (cta imported twice with distinct prefixes).
        let dir4 = TempDir::new().unwrap();
        write_file(
            dir4.path(),
            "fieldsets/cta.yaml",
            r#"
handle: cta
title: CTA
fields:
  - handle: label
    display: Label
    type: text
  - handle: url
    display: URL
    type: text
    show_when:
      truthy:
        field: label
"#,
        );
        write_file(
            dir4.path(),
            "blueprints/collections/pages/landing.yaml",
            r#"
handle: landing
title: Landing Page
sections:
  main:
    display: Actions
    fields:
      - import: cta
        prefix: primary_
      - import: cta
        prefix: secondary_
"#,
        );
        let reg = BlueprintRegistry::load_from_disk(dir4.path()).unwrap();
        // Namespace derived automatically from directory `collections/pages`.
        let landing = reg.get_blueprint("collections/pages/landing").unwrap();
        let resolved = landing.resolve_fields(&reg.fieldsets, &reg.blocks).unwrap();
        let handles: Vec<&str> = resolved.iter().map(|r| r.field.handle.as_str()).collect();
        assert_eq!(
            handles,
            vec!["primary_label", "primary_url", "secondary_label", "secondary_url"]
        );
        assert_eq!(
            resolved[1].field.show_when,
            Some(ConditionExpr::Truthy {
                field: "primary_label".into()
            })
        );
        assert_eq!(
            resolved[3].field.show_when,
            Some(ConditionExpr::Truthy {
                field: "secondary_label".into()
            })
        );
    }

    #[test]
    fn group_scoping_keeps_child_prefix_fresh_and_resolves_nested_imports() {
        let dir = TempDir::new().unwrap();
        write_file(
            dir.path(),
            "fieldsets/link_pair.yaml",
            r#"
handle: link_pair
title: Link Pair
fields:
  - handle: label
    display: Label
    type: text
  - handle: url
    display: URL
    type: text
    show_when:
      truthy:
        field: label
"#,
        );
        write_file(
            dir.path(),
            "fieldsets/card.yaml",
            r#"
handle: card
title: Card
fields:
  - handle: meta
    display: Meta Group
    type: group
    config:
      fields:
        - import: link_pair
          prefix: btn_
"#,
        );
        write_file(
            dir.path(),
            "blueprints/globals/site.yaml",
            r#"
handle: site
title: Site
sections:
  main:
    display: Main
    fields:
      - import: card
        prefix: seo_
"#,
        );

        let reg = BlueprintRegistry::load_from_disk(dir.path()).unwrap();
        let site = reg.get_blueprint("globals/site").unwrap();
        let resolved = site.resolve_fields(&reg.fieldsets, &reg.blocks).unwrap();
        assert_eq!(resolved.len(), 1);
        // Only the group field itself gets `seo_`.
        assert_eq!(resolved[0].field.handle, "seo_meta");

        // Group's resolved child fields start with fresh `""` + inner `btn_` (NOT `seo_btn_`).
        let children =
            parse_group_entries(&resolved[0].field.handle, &resolved[0].field.config).unwrap();
        assert_eq!(children.len(), 2);
        match (&children[0], &children[1]) {
            (BlueprintFieldEntry::Inline(c0), BlueprintFieldEntry::Inline(c1)) => {
                assert_eq!(c0.handle, "btn_label");
                assert_eq!(c1.handle, "btn_url");
                assert_eq!(
                    c1.show_when,
                    Some(ConditionExpr::Truthy {
                        field: "btn_label".into()
                    })
                );
            }
            _ => panic!("expected resolved inline child definitions in group config.fields"),
        }
    }

    #[test]
    fn fixture_c_security_yaml12_traps_duplicate_keys_anchor_bomb_and_size_limit() {
        // 1. YAML 1.1 traps preserved as strings in default & config.
        let trap_yaml = r#"
handle: traps
title: Trap Test
sections:
  main:
    display: Main
    fields:
      - handle: country
        display: Country
        type: text
        default: NO
        config:
          flag_yes: yes
          flag_no: no
          power_on: on
          power_off: off
          postal_code: 02138
          sku: 1_000
          actual_bool: true
"#;
        let bp = Blueprint::from_yaml_str(trap_yaml).unwrap();
        let BlueprintFieldEntry::Inline(field) = &bp.sections["main"].fields[0] else {
            panic!("expected inline field");
        };
        assert_eq!(field.default, Some(FieldValue::String("NO".into())));
        assert_eq!(field.config.get("flag_yes"), Some(&json!("yes")));
        assert_eq!(field.config.get("flag_no"), Some(&json!("no")));
        assert_eq!(field.config.get("power_on"), Some(&json!("on")));
        assert_eq!(field.config.get("power_off"), Some(&json!("off")));
        assert_eq!(field.config.get("postal_code"), Some(&json!("02138")));
        assert_eq!(field.config.get("sku"), Some(&json!("1_000")));
        assert_eq!(field.config.get("actual_bool"), Some(&json!(true)));

        // 2. Duplicate key rejection.
        let dup_yaml = "handle: dup_test\ntitle: First\ntitle: Second\n";
        assert!(matches!(
            Blueprint::from_yaml_str(dup_yaml),
            Err(BlueprintError::YamlParse { .. })
        ));

        // 3. Anchor-bomb rejection (`max_anchors: 0`).
        let bomb_yaml = r#"
handle: bomb
title: Bomb
sections:
  main:
    display: Main
    fields:
      - handle: payload
        display: Payload
        type: text
        config:
          a: &a ["lol", "lol", "lol", "lol", "lol"]
          b: &b [*a, *a, *a, *a, *a]
          c: [*b, *b, *b, *b, *b]
"#;
        assert!(matches!(
            Blueprint::from_yaml_str(bomb_yaml),
            Err(BlueprintError::YamlParse { .. })
        ));

        // 4. Oversized file rejection (> 1 MiB) both from string and from disk.
        let oversized = format!(
            "handle: big\ntitle: Big\ndescription: {}\n",
            "x".repeat(MAX_SCHEMA_YAML_BYTES + 10)
        );
        assert!(matches!(
            Blueprint::from_yaml_str(&oversized),
            Err(BlueprintError::FileTooLarge {
                limit: MAX_SCHEMA_YAML_BYTES,
                ..
            })
        ));

        let dir = TempDir::new().unwrap();
        write_file(dir.path(), "blueprints/big.yaml", &oversized);
        assert!(matches!(
            BlueprintRegistry::load_from_disk(dir.path()),
            Err(BlueprintError::FileTooLarge {
                path: Some(_),
                limit: MAX_SCHEMA_YAML_BYTES,
                ..
            })
        ));

        // 5. Invalid handle, width, and regex rejection.
        assert!(matches!(
            Blueprint::from_yaml_str("handle: BadHandle\ntitle: Bad\n"),
            Err(BlueprintError::InvalidHandle { .. })
        ));
        assert!(matches!(
            Blueprint::from_yaml_str(
                "handle: ok\ntitle: OK\nsections:\n  main:\n    display: M\n    fields:\n      - handle: a\n        display: A\n        type: text\n        width: 40\n"
            ),
            Err(BlueprintError::InvalidWidth { width: 40, .. })
        ));
        assert!(matches!(
            Blueprint::from_yaml_str(
                "handle: ok\ntitle: OK\nsections:\n  main:\n    display: M\n    fields:\n      - handle: a\n        display: A\n        type: text\n        validate:\n          - rule: regex\n            pattern: \"(unclosed\"\n"
            ),
            Err(BlueprintError::InvalidRegex { .. })
        ));
    }

    #[cfg(unix)]
    #[test]
    fn load_from_disk_rejects_symlink_escaping_sandbox() {
        use std::os::unix::fs::symlink;

        let sandbox = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        let secret = outside.path().join("escaped.yaml");
        fs::write(&secret, "handle: secret\ntitle: Secret\n").unwrap();

        fs::create_dir_all(sandbox.path().join("blueprints")).unwrap();
        symlink(&secret, sandbox.path().join("blueprints/escape.yaml")).unwrap();

        let err = BlueprintRegistry::load_from_disk(sandbox.path()).unwrap_err();
        assert!(
            matches!(err, BlueprintError::SafePath(SafePathError::SymlinkEscape { .. })),
            "expected SafePath SymlinkEscape, got {err:?}"
        );
    }

    #[test]
    fn empty_workspace_loads_cleanly_with_empty_maps() {
        let dir = TempDir::new().unwrap();
        let reg = BlueprintRegistry::load_from_disk(dir.path()).unwrap();
        assert!(reg.blueprints.is_empty());
        assert!(reg.fieldsets.is_empty());
        assert!(reg.blocks.is_empty());
    }

    #[test]
    fn field_definition_visibility_combines_show_when_and_hide_when() {
        let dir = TempDir::new().unwrap();
        write_fixture_a(dir.path());
        let reg = BlueprintRegistry::load_from_disk(dir.path()).unwrap();
        let article = reg.get_blueprint("collections/articles/article").unwrap();
        let resolved = article.resolve_fields(&reg.fieldsets, &reg.blocks).unwrap();
        let canonical = &resolved
            .iter()
            .find(|r| r.field.handle == "seo_canonical_url")
            .unwrap()
            .field;

        // `show_when: not(root.featured == false)`, `hide_when: seo_noindex == true`.
        let mut data = IndexMap::new();
        data.insert("featured".into(), FieldValue::Bool(true));
        data.insert("seo_noindex".into(), FieldValue::Bool(false));
        assert!(canonical.is_visible(&data));

        // Toggling `seo_noindex: true` hides it even though `show_when` is true.
        data.insert("seo_noindex".into(), FieldValue::Bool(true));
        assert!(!canonical.is_visible(&data));

        // Setting `featured: false` hides it even when `seo_noindex: false`.
        data.insert("seo_noindex".into(), FieldValue::Bool(false));
        data.insert("featured".into(), FieldValue::Bool(false));
        assert!(!canonical.is_visible(&data));
    }

    #[test]
    fn is_multiple_follows_r1_1_priority_order() {
        let make_field = |ft: FieldType, config: Value, validate: Vec<ValidationRule>| FieldDefinition {
            handle: "f".into(),
            display: "F".into(),
            field_type: ft,
            instructions: None,
            required: false,
            localizable: false,
            width: 100,
            default: None,
            validate,
            show_when: None,
            hide_when: None,
            config: config
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        };

        // Defaults: asset -> false, entries -> true, terms -> true, select -> false, checkboxes -> true.
        assert!(!make_field(FieldType::Asset, json!({}), vec![]).is_multiple());
        assert!(make_field(FieldType::Entries, json!({}), vec![]).is_multiple());
        assert!(make_field(FieldType::Terms, json!({}), vec![]).is_multiple());
        assert!(!make_field(FieldType::Select, json!({}), vec![]).is_multiple());
        assert!(make_field(FieldType::Checkboxes, json!({}), vec![]).is_multiple());

        // Priority 1: explicit `config.multiple` overrides `max_items: 1` and `min_items: 1`.
        assert!(
            make_field(
                FieldType::Asset,
                json!({"multiple": true, "max_items": 1}),
                vec![]
            )
            .is_multiple()
        );
        assert!(
            !make_field(
                FieldType::Entries,
                json!({"multiple": false}),
                vec![ValidationRule::MinItems { value: 1 }]
            )
            .is_multiple()
        );

        // Priority 2: `max_items == 1` forces single mode on `entries`/`terms`.
        assert!(!make_field(FieldType::Entries, json!({"max_items": 1}), vec![]).is_multiple());
        assert!(
            !make_field(
                FieldType::Terms,
                json!({}),
                vec![ValidationRule::MaxItems { value: 1 }]
            )
            .is_multiple()
        );

        // Priority 3: `max_items > 1` or `min_items` forces array mode on `asset`.
        assert!(make_field(FieldType::Asset, json!({"max_items": 5}), vec![]).is_multiple());
        assert!(
            make_field(
                FieldType::Asset,
                json!({}),
                vec![ValidationRule::MinItems { value: 1 }]
            )
            .is_multiple()
        );
    }

    #[test]
    fn end_to_end_coerce_data_for_blueprint_with_fixture_d() {
        let dir = TempDir::new().unwrap();
        write_fixture_a(dir.path());
        // Add a Fixture D blueprint exercising dates vs strings, empty arrays, Aesop, Replicator, and unknown keys.
        write_file(
            dir.path(),
            "blueprints/collections/articles/fixture_d.yaml",
            r#"
handle: fixture_d
namespace: collections/articles
title: Fixture D
sections:
  main:
    display: Main
    fields:
      - handle: version_label
        display: Version Label
        type: text
      - handle: publish_date
        display: Publish Date
        type: date
        config:
          time_enabled: false
      - handle: published_at_text
        display: Published At Text
        type: text
      - handle: event_start
        display: Event Start
        type: date
        config:
          time_enabled: true
      - handle: postal_code
        display: Postal Code
        type: text
      - handle: empty_tags
        display: Empty Tags
        type: terms
      - handle: empty_blocks
        display: Empty Blocks
        type: replicator
        config:
          blocks: ["hero"]
      - handle: empty_aesop
        display: Empty Aesop
        type: aesop
        config:
          sets: ["callout"]
      - handle: content
        display: Content
        type: aesop
        config:
          sets: ["callout"]
      - handle: blocks
        display: Blocks
        type: replicator
        config:
          blocks: ["hero", "callout"]
"#,
        );

        let reg = BlueprintRegistry::load_from_disk(dir.path()).unwrap();
        let bp = reg
            .get_blueprint("collections/articles/fixture_d")
            .unwrap();

        let payload = json!({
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
            ],
            "unknown_frontmatter_key": "2026-12-01"
        });

        let raw: IndexMap<String, Value> = payload
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();

        let (coerced, errors) = coerce_data_for_blueprint(
            raw,
            bp,
            &reg.fieldsets,
            &reg.blocks,
            CoercionOptions::default(),
        );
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
        assert_eq!(
            coerced.get("event_start"),
            Some(&FieldValue::DateTime(
                Utc.with_ymd_and_hms(2026, 12, 1, 14, 30, 0).unwrap()
            ))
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

        // Unknown frontmatter key preserved losslessly in Tier-1 String form.
        assert_eq!(
            coerced.get("unknown_frontmatter_key"),
            Some(&FieldValue::String("2026-12-01".into()))
        );

        // Plain-text extraction matches Fixture D assertions exactly.
        let content = coerced.get("content").unwrap();
        assert!(matches!(content, FieldValue::Aesop(nodes) if nodes.len() == 3));
        assert_eq!(
            content.as_plain_text(),
            "Hello Stoke Fast flat-file CMS. tip Enabled callout text."
        );

        let blocks = coerced.get("blocks").unwrap();
        assert!(matches!(blocks, FieldValue::Replicator(b) if b.len() == 2));
        assert_eq!(blocks.as_plain_text(), "Build in Rust Get Started /docs");

        // Also test single-field wrappers (`coerce_value_for_field` & `from_json_with_field`).
        let resolved = bp.resolve_fields(&reg.fieldsets, &reg.blocks).unwrap();
        let publish_date_field = &resolved
            .iter()
            .find(|r| r.field.handle == "publish_date")
            .unwrap()
            .field;
        let single_from_json = from_json_with_field(
            &json!("2026-12-01"),
            publish_date_field,
            &reg.fieldsets,
            &reg.blocks,
            CoercionOptions::default(),
        )
        .unwrap();
        assert_eq!(
            single_from_json,
            FieldValue::Date(NaiveDate::from_ymd_opt(2026, 12, 1).unwrap())
        );

        let single_coerced = coerce_value_for_field(
            FieldValue::String("2026-12-01".into()),
            publish_date_field,
            &reg.fieldsets,
            &reg.blocks,
            CoercionOptions::default(),
        )
        .unwrap();
        assert_eq!(single_coerced, single_from_json);

        // Verify AesopNode::Set and ReplicatorBlock types are strongly typed.
        if let FieldValue::Aesop(nodes) = content {
            assert!(matches!(
                &nodes[1],
                AesopNode::Set { block_type, enabled: true, .. } if block_type == "callout"
            ));
        }
        if let FieldValue::Replicator(blks) = blocks {
            assert!(matches!(
                &blks[0],
                ReplicatorBlock { block_type, enabled: true, .. } if block_type == "hero"
            ));
        }
    }

    #[test]
    fn enforces_import_and_container_nesting_depth_caps() {
        // 1. Fieldset import chain of depth 9 (> MAX_IMPORT_DEPTH = 8) fails.
        let dir = TempDir::new().unwrap();
        for i in 0..=MAX_IMPORT_DEPTH {
            let body = if i < MAX_IMPORT_DEPTH {
                format!(
                    "handle: fs_{i}\ntitle: FS {i}\nfields:\n  - import: fs_{next}\n",
                    next = i + 1
                )
            } else {
                format!(
                    "handle: fs_{i}\ntitle: FS {i}\nfields:\n  - handle: leaf\n    display: Leaf\n    type: text\n"
                )
            };
            write_file(dir.path(), &format!("fieldsets/fs_{i}.yaml"), &body);
        }
        write_file(
            dir.path(),
            "blueprints/deep.yaml",
            "handle: deep\ntitle: Deep\nsections:\n  main:\n    display: Main\n    fields:\n      - import: fs_0\n",
        );
        let err = BlueprintRegistry::load_from_disk(dir.path()).unwrap_err();
        assert!(
            matches!(
                err,
                BlueprintError::MaxNestingDepthExceeded {
                    kind: "fieldset import",
                    max_depth: MAX_IMPORT_DEPTH,
                    ..
                }
            ),
            "expected MaxNestingDepthExceeded for import depth, got {err:?}"
        );

        // 2. Block nesting chain of depth 9 (> MAX_NESTING_DEPTH = 8) fails.
        let dir2 = TempDir::new().unwrap();
        for i in 0..=MAX_NESTING_DEPTH {
            let body = if i < MAX_NESTING_DEPTH {
                format!(
                    "handle: blk_{i}\nnamespace: blocks\ntitle: Blk {i}\nsections:\n  main:\n    display: Main\n    fields:\n      - handle: child\n        display: Child\n        type: replicator\n        config:\n          blocks: [\"blk_{next}\"]\n",
                    next = i + 1
                )
            } else {
                format!(
                    "handle: blk_{i}\nnamespace: blocks\ntitle: Blk {i}\nsections:\n  main:\n    display: Main\n    fields:\n      - handle: leaf\n        display: Leaf\n        type: text\n"
                )
            };
            write_file(dir2.path(), &format!("blocks/blk_{i}.yaml"), &body);
        }
        write_file(
            dir2.path(),
            "blueprints/deep_blocks.yaml",
            "handle: deep_blocks\ntitle: Deep Blocks\nsections:\n  main:\n    display: Main\n    fields:\n      - handle: root_blocks\n        display: Root Blocks\n        type: replicator\n        config:\n          blocks: [\"blk_0\"]\n",
        );
        let err2 = BlueprintRegistry::load_from_disk(dir2.path()).unwrap_err();
        assert!(
            matches!(
                err2,
                BlueprintError::MaxNestingDepthExceeded {
                    kind: "schema container",
                    max_depth: MAX_NESTING_DEPTH,
                    ..
                }
            ),
            "expected MaxNestingDepthExceeded for block depth, got {err2:?}"
        );
    }

    #[test]
    fn rejects_direct_block_self_cycle_missing_refs_duplicate_keys_and_group_collisions() {
        // 1. Direct block self-cycle (`self_blk -> self_blk`).
        let dir1 = TempDir::new().unwrap();
        write_file(
            dir1.path(),
            "blocks/self_blk.yaml",
            r#"
handle: self_blk
title: Self Block
sections:
  main:
    display: Main
    fields:
      - handle: recurse
        display: Recurse
        type: replicator
        config:
          blocks: ["self_blk"]
"#,
        );
        let err1 = BlueprintRegistry::load_from_disk(dir1.path()).unwrap_err();
        assert!(
            matches!(
                err1,
                BlueprintError::CircularBlockReference { ref cycle }
                    if cycle == &vec!["self_blk".to_owned(), "self_blk".to_owned()]
            ),
            "expected direct block self cycle, got {err1:?}"
        );

        // 2. Missing fieldset reference.
        let dir2 = TempDir::new().unwrap();
        write_file(
            dir2.path(),
            "blueprints/page.yaml",
            "handle: page\ntitle: Page\nsections:\n  main:\n    display: Main\n    fields:\n      - import: nonexistent\n",
        );
        assert!(matches!(
            BlueprintRegistry::load_from_disk(dir2.path()),
            Err(BlueprintError::MissingFieldset { ref handle, .. }) if handle == "nonexistent"
        ));

        // 3. Missing block reference.
        let dir3 = TempDir::new().unwrap();
        write_file(
            dir3.path(),
            "blueprints/page.yaml",
            "handle: page\ntitle: Page\nsections:\n  main:\n    display: Main\n    fields:\n      - handle: body\n        display: Body\n        type: replicator\n        config:\n          blocks: [\"missing_block\"]\n",
        );
        assert!(matches!(
            BlueprintRegistry::load_from_disk(dir3.path()),
            Err(BlueprintError::MissingBlock { ref handle, .. }) if handle == "missing_block"
        ));

        // 4. Duplicate key across two files on disk.
        let dir4 = TempDir::new().unwrap();
        write_file(
            dir4.path(),
            "fieldsets/a.yaml",
            "handle: shared\ntitle: A\nfields: []\n",
        );
        write_file(
            dir4.path(),
            "fieldsets/b.yaml",
            "handle: shared\ntitle: B\nfields: []\n",
        );
        assert!(matches!(
            BlueprintRegistry::load_from_disk(dir4.path()),
            Err(BlueprintError::DuplicateKey {
                kind: "fieldset",
                ref key,
                ..
            }) if key == "shared"
        ));

        // 5. Duplicate child handle inside a Group.
        let dir5 = TempDir::new().unwrap();
        write_file(
            dir5.path(),
            "blueprints/page.yaml",
            r#"
handle: page
title: Page
sections:
  main:
    display: Main
    fields:
      - handle: card
        display: Card
        type: group
        config:
          fields:
            - handle: title
              display: First
              type: text
            - handle: title
              display: Second
              type: text
"#,
        );
        assert!(matches!(
            BlueprintRegistry::load_from_disk(dir5.path()),
            Err(BlueprintError::DuplicateFieldHandle { ref handle, .. }) if handle == "title"
        ));
    }

    #[test]
    fn coerces_nested_group_children_and_preserves_unknown_group_keys() {
        let bp = Blueprint::from_yaml_str(
            r#"
handle: event
title: Event
sections:
  main:
    display: Main
    fields:
      - handle: schedule
        display: Schedule
        type: group
        config:
          fields:
            - handle: start_date
              display: Start Date
              type: date
              config:
                time_enabled: false
            - handle: capacity
              display: Capacity
              type: number
              config:
                integer: true
"#,
        )
        .unwrap();

        let raw: IndexMap<String, Value> = json!({
            "schedule": {
                "start_date": "2026-12-06",
                "capacity": 250,
                "extra_note": "kept in tier-1"
            }
        })
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();

        let (coerced, errors) = coerce_data_for_blueprint(
            raw,
            &bp,
            &HashMap::new(),
            &HashMap::new(),
            CoercionOptions::default(),
        );
        assert!(errors.is_empty(), "unexpected errors: {errors:?}");

        let Some(FieldValue::Map(schedule)) = coerced.get("schedule") else {
            panic!("expected schedule Map");
        };
        assert_eq!(
            schedule.get("start_date"),
            Some(&FieldValue::Date(
                NaiveDate::from_ymd_opt(2026, 12, 6).unwrap()
            ))
        );
        assert_eq!(schedule.get("capacity"), Some(&FieldValue::Integer(250)));
        assert_eq!(
            schedule.get("extra_note"),
            Some(&FieldValue::String("kept in tier-1".into()))
        );
    }

    #[test]
    fn load_from_disk_rejects_anchors_bombs_merge_keys_and_preserves_condition_yaml11_traps() {
        // 1. Simple anchor / alias rejected by load_from_disk.
        let dir_anchor = TempDir::new().unwrap();
        write_file(
            dir_anchor.path(),
            "blueprints/anchored.yaml",
            r#"
handle: anchored
title: &t Anchored
description: *t
sections: {}
"#,
        );
        assert!(matches!(
            BlueprintRegistry::load_from_disk(dir_anchor.path()),
            Err(BlueprintError::YamlParse { path: Some(_), .. })
        ));

        // 2. Billion-laughs anchor bomb rejected by load_from_disk.
        let dir_bomb = TempDir::new().unwrap();
        write_file(
            dir_bomb.path(),
            "blueprints/bomb.yaml",
            r#"
handle: bomb
title: Bomb
sections:
  main:
    display: Main
    fields:
      - handle: payload
        display: Payload
        type: text
        config:
          a: &a ["lol", "lol", "lol", "lol", "lol"]
          b: &b [*a, *a, *a, *a, *a]
          c: [*b, *b, *b, *b, *b]
"#,
        );
        assert!(matches!(
            BlueprintRegistry::load_from_disk(dir_bomb.path()),
            Err(BlueprintError::YamlParse { path: Some(_), .. })
        ));

        // 3. YAML merge key (`<<`) rejected by load_from_disk.
        let dir_merge = TempDir::new().unwrap();
        write_file(
            dir_merge.path(),
            "blueprints/merge.yaml",
            r#"
handle: merge_test
title: Merge Test
sections:
  main:
    display: Main
    fields:
      - handle: payload
        display: Payload
        type: text
        config:
          <<:
            a: 1
"#,
        );
        assert!(matches!(
            BlueprintRegistry::load_from_disk(dir_merge.path()),
            Err(BlueprintError::YamlParse { path: Some(_), .. })
        ));

        // 4. YAML 1.1 trap strings in `show_when` / `hide_when` `value` and `values` stay strings.
        let cond_traps_yaml = r#"
handle: cond_traps
title: Condition Traps
sections:
  main:
    display: Main
    fields:
      - handle: country_note
        display: Country Note
        type: text
        show_when:
          all:
            conditions:
              - equals:
                  field: country
                  value: NO
              - in:
                  field: flags
                  values: [yes, no, on, off, 02138, 1_000]
        hide_when:
          equals:
            field: state
            value: off
"#;
        let bp = Blueprint::from_yaml_str(cond_traps_yaml).unwrap();
        let BlueprintFieldEntry::Inline(field) = &bp.sections["main"].fields[0] else {
            panic!("expected inline field");
        };
        assert_eq!(
            field.show_when,
            Some(ConditionExpr::All {
                conditions: vec![
                    ConditionExpr::Equals {
                        field: "country".into(),
                        value: json!("NO"),
                    },
                    ConditionExpr::In {
                        field: "flags".into(),
                        values: vec![
                            json!("yes"),
                            json!("no"),
                            json!("on"),
                            json!("off"),
                            json!("02138"),
                            json!("1_000"),
                        ],
                    },
                ],
            })
        );
        assert_eq!(
            field.hide_when,
            Some(ConditionExpr::Equals {
                field: "state".into(),
                value: json!("off"),
            })
        );
    }

    #[cfg(unix)]
    #[test]
    fn load_from_disk_rejects_all_symlink_escape_vectors() {
        use std::os::unix::fs::symlink;

        let outside = TempDir::new().unwrap();
        let outside_dir = outside.path().join("ext_dir");
        fs::create_dir_all(&outside_dir).unwrap();
        let outside_yaml = outside.path().join("escaped.yaml");
        fs::write(&outside_yaml, "handle: escaped\ntitle: Escaped\n").unwrap();

        // 1. Symlinked root `blueprints/`, `fieldsets/`, and `blocks/` directories pointing outside.
        for dir_name in ["blueprints", "fieldsets", "blocks"] {
            let sandbox = TempDir::new().unwrap();
            symlink(&outside_dir, sandbox.path().join(dir_name)).unwrap();
            let err = BlueprintRegistry::load_from_disk(sandbox.path()).unwrap_err();
            assert!(
                matches!(err, BlueprintError::SafePath(SafePathError::SymlinkEscape { .. })),
                "expected SymlinkEscape for root '{dir_name}/', got {err:?}"
            );
        }

        // 2. Symlinked subdirectory under `blueprints/` pointing outside.
        let sandbox_sub = TempDir::new().unwrap();
        fs::create_dir_all(sandbox_sub.path().join("blueprints/collections")).unwrap();
        symlink(
            &outside_dir,
            sandbox_sub.path().join("blueprints/collections/escaped_sub"),
        )
        .unwrap();
        assert!(matches!(
            BlueprintRegistry::load_from_disk(sandbox_sub.path()),
            Err(BlueprintError::SafePath(SafePathError::SymlinkEscape { .. }))
        ));

        // 3. Symlinked `.yaml` file under `fieldsets/` pointing outside.
        let sandbox_fs = TempDir::new().unwrap();
        fs::create_dir_all(sandbox_fs.path().join("fieldsets")).unwrap();
        symlink(&outside_yaml, sandbox_fs.path().join("fieldsets/escaped.yaml")).unwrap();
        assert!(matches!(
            BlueprintRegistry::load_from_disk(sandbox_fs.path()),
            Err(BlueprintError::SafePath(SafePathError::SymlinkEscape { .. }))
        ));

        // 4. Symlinked `.yaml` file under `blocks/` pointing outside.
        let sandbox_blk = TempDir::new().unwrap();
        fs::create_dir_all(sandbox_blk.path().join("blocks")).unwrap();
        symlink(&outside_yaml, sandbox_blk.path().join("blocks/escaped.yaml")).unwrap();
        assert!(matches!(
            BlueprintRegistry::load_from_disk(sandbox_blk.path()),
            Err(BlueprintError::SafePath(SafePathError::SymlinkEscape { .. }))
        ));

        // 5. Dangling symlink pointing outside root.
        let sandbox_dangling = TempDir::new().unwrap();
        fs::create_dir_all(sandbox_dangling.path().join("blueprints")).unwrap();
        symlink(
            outside.path().join("does_not_exist.yaml"),
            sandbox_dangling.path().join("blueprints/dangling.yaml"),
        )
        .unwrap();
        assert!(matches!(
            BlueprintRegistry::load_from_disk(sandbox_dangling.path()),
            Err(BlueprintError::SafePath(SafePathError::SymlinkEscape { .. }))
        ));
    }

    #[test]
    fn rejects_circular_import_inside_group_and_allows_block_diamond_dag() {
        // 1. Circular fieldset import through a `FieldType::Group`: fs_group -> group -> import fs_group.
        let dir_cycle = TempDir::new().unwrap();
        write_file(
            dir_cycle.path(),
            "fieldsets/fs_group.yaml",
            r#"
handle: fs_group
title: Recursive Group Fieldset
fields:
  - handle: nested
    display: Nested
    type: group
    config:
      fields:
        - import: fs_group
"#,
        );
        let err = BlueprintRegistry::load_from_disk(dir_cycle.path()).unwrap_err();
        assert!(
            matches!(
                err,
                BlueprintError::CircularFieldsetImport { ref cycle }
                    if cycle == &vec!["fs_group".to_owned(), "fs_group".to_owned()]
            ),
            "expected CircularFieldsetImport inside group, got {err:?}"
        );

        // 2. Valid block-level diamond DAG: `block_a` and `block_b` both reference `callout`.
        let dir_dag = TempDir::new().unwrap();
        write_file(
            dir_dag.path(),
            "blocks/callout.yaml",
            r#"
handle: callout
namespace: blocks
title: Callout
sections:
  main:
    display: Main
    fields:
      - handle: text
        display: Text
        type: text
"#,
        );
        write_file(
            dir_dag.path(),
            "blocks/block_a.yaml",
            r#"
handle: block_a
namespace: blocks
title: Block A
sections:
  main:
    display: Main
    fields:
      - handle: body
        display: Body
        type: aesop
        config:
          sets: ["callout"]
"#,
        );
        write_file(
            dir_dag.path(),
            "blocks/block_b.yaml",
            r#"
handle: block_b
namespace: blocks
title: Block B
sections:
  main:
    display: Main
    fields:
      - handle: items
        display: Items
        type: replicator
        config:
          blocks: ["callout"]
"#,
        );
        write_file(
            dir_dag.path(),
            "blueprints/collections/pages/diamond.yaml",
            r#"
handle: diamond
title: Diamond
sections:
  main:
    display: Main
    fields:
      - handle: layout
        display: Layout
        type: replicator
        config:
          blocks: ["block_a", "block_b", "callout"]
"#,
        );
        let reg = BlueprintRegistry::load_from_disk(dir_dag.path()).unwrap();
        let bp = reg.get_blueprint("collections/pages/diamond").unwrap();
        let resolved = bp.resolve_fields(&reg.fieldsets, &reg.blocks).unwrap();
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].field.handle, "layout");
    }

    #[test]
    fn rejects_invalid_config_min_items() {
        let negative = r#"
handle: bad_min
title: Bad Min
sections:
  main:
    display: Main
    fields:
      - handle: gallery
        display: Gallery
        type: asset
        config:
          min_items: -1
"#;
        assert!(matches!(
            Blueprint::from_yaml_str(negative),
            Err(BlueprintError::InvalidFieldConfig { ref handle, .. }) if handle == "gallery"
        ));

        let string_min = r#"
handle: bad_min_str
title: Bad Min String
sections:
  main:
    display: Main
    fields:
      - handle: tags
        display: Tags
        type: terms
        config:
          min_items: "two"
"#;
        assert!(matches!(
            Blueprint::from_yaml_str(string_min),
            Err(BlueprintError::InvalidFieldConfig { ref handle, .. }) if handle == "tags"
        ));
    }

    #[test]
    fn rejects_reserved_top_level_field_handles_in_blocks_inline_and_imported() {
        for reserved in ["id", "type", "enabled"] {
            let dir = TempDir::new().unwrap();
            write_file(
                dir.path(),
                "blocks/bad_block.yaml",
                &format!(
                    r#"
handle: bad_block
namespace: blocks
title: Bad Block
sections:
  main:
    display: Main
    fields:
      - handle: {reserved}
        display: Reserved
        type: text
"#
                ),
            );
            assert!(matches!(
                BlueprintRegistry::load_from_disk(dir.path()),
                Err(BlueprintError::ReservedBlockFieldHandle { ref block, ref handle, .. })
                    if block == "bad_block" && handle == reserved
            ));
        }

        // Also reject reserved handles introduced indirectly via an `import:` fieldset.
        let dir_imp = TempDir::new().unwrap();
        write_file(
            dir_imp.path(),
            "fieldsets/meta.yaml",
            r#"
handle: meta
title: Meta
fields:
  - handle: type
    display: Type
    type: text
"#,
        );
        write_file(
            dir_imp.path(),
            "blocks/card.yaml",
            r#"
handle: card
title: Card
sections:
  main:
    display: Main
    fields:
      - import: meta
"#,
        );
        assert!(matches!(
            BlueprintRegistry::load_from_disk(dir_imp.path()),
            Err(BlueprintError::ReservedBlockFieldHandle { ref block, ref handle, .. })
                if block == "card" && handle == "type"
        ));

        // Importing the same fieldset WITH a prefix (e.g., `meta_type`) is valid, and nested
        // Group child fields named `type` inside a block are also valid.
        let dir_ok = TempDir::new().unwrap();
        write_file(
            dir_ok.path(),
            "fieldsets/meta.yaml",
            r#"
handle: meta
title: Meta
fields:
  - handle: type
    display: Type
    type: text
"#,
        );
        write_file(
            dir_ok.path(),
            "blocks/card.yaml",
            r#"
handle: card
title: Card
sections:
  main:
    display: Main
    fields:
      - import: meta
        prefix: meta_
      - handle: details
        display: Details
        type: group
        config:
          fields:
            - handle: type
              display: Nested Type
              type: text
"#,
        );
        let reg = BlueprintRegistry::load_from_disk(dir_ok.path()).unwrap();
        assert!(reg.get_block("card").is_some());
    }

    #[test]
    fn rejects_mismatched_explicit_namespace_in_blocks_dir() {
        let dir = TempDir::new().unwrap();
        write_file(
            dir.path(),
            "blocks/hero.yaml",
            r#"
handle: hero
namespace: collections/articles
title: Spoofed Block
sections:
  main:
    display: Main
    fields:
      - handle: headline
        display: Headline
        type: text
"#,
        );
        assert!(matches!(
            BlueprintRegistry::load_from_disk(dir.path()),
            Err(BlueprintError::InvalidHandle {
                kind: "block namespace",
                ref value,
            }) if value == "collections/articles"
        ));
    }

    #[test]
    fn rejects_inverted_validation_bounds() {
        let bad_len = r#"
handle: bad_len
title: Bad Len
sections:
  main:
    display: Main
    fields:
      - handle: title
        display: Title
        type: text
        validate:
          - rule: min_length
            value: 50
          - rule: max_length
            value: 10
"#;
        assert!(matches!(
            Blueprint::from_yaml_str(bad_len),
            Err(BlueprintError::InvalidFieldConfig { ref handle, .. }) if handle == "title"
        ));

        let bad_num = r#"
handle: bad_num
title: Bad Num
sections:
  main:
    display: Main
    fields:
      - handle: score
        display: Score
        type: number
        validate:
          - rule: min
            value: 100
          - rule: max
            value: 10
"#;
        assert!(matches!(
            Blueprint::from_yaml_str(bad_num),
            Err(BlueprintError::InvalidFieldConfig { ref handle, .. }) if handle == "score"
        ));

        let bad_items = r#"
handle: bad_items
title: Bad Items
sections:
  main:
    display: Main
    fields:
      - handle: tags
        display: Tags
        type: terms
        config:
          min_items: 5
        validate:
          - rule: max_items
            value: 2
"#;
        assert!(matches!(
            Blueprint::from_yaml_str(bad_items),
            Err(BlueprintError::InvalidFieldConfig { ref handle, .. }) if handle == "tags"
        ));
    }

    #[test]
    fn has_nested_localizable_memoizes_unrestricted_cyclic_block_graphs() {
        let mut blocks: HashMap<String, Arc<Blueprint>> = HashMap::new();
        for idx in 0..12 {
            let yaml = format!(
                r#"
handle: blk_{idx}
namespace: blocks
title: Block {idx}
sections:
  main:
    display: Main
    fields:
      - handle: nested
        display: Nested
        type: replicator
"#
            );
            let bp = Blueprint::from_yaml_str(&yaml).unwrap();
            blocks.insert(format!("blk_{idx}"), Arc::new(bp));
        }

        let root_bp = Blueprint::from_yaml_str(
            r#"
handle: page
title: Page
sections:
  main:
    display: Main
    fields:
      - handle: sections
        display: Sections
        type: replicator
"#,
        )
        .unwrap();
        let resolved = root_bp.resolve_fields(&HashMap::new(), &blocks).unwrap();
        let sections_field = &resolved[0].field;
        // Without negative depth memoization, 12 unrestricted blocks would explore > 10^8 paths.
        assert!(!sections_field.has_nested_localizable(&HashMap::new(), &blocks));
    }
}
