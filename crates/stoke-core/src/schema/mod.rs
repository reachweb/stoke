//! Core CMS schema AST: element references, entry lifecycle statuses, recursive `FieldValue`
//! types, YAML Blueprint / Fieldset / Block parsers, and conditional visibility expressions.

pub mod blueprint;
pub mod condition;
pub mod element;
pub mod field_value;
pub mod fieldset;
pub mod json_schema;
pub mod seo;

pub use blueprint::{
    Blueprint, BlueprintError, BlueprintFieldEntry, BlueprintRegistry, BlueprintSection,
    FieldDefinition, FieldType, MAX_IMPORT_DEPTH, MAX_NESTING_DEPTH, MAX_SCHEMA_YAML_BYTES,
    PresentationItem, PresentationKind, ResolvedField, ResolvedLayoutItem, SectionPlacement,
    ValidationRule, coerce_data_for_blueprint, coerce_value_for_field, from_json_with_field,
    is_valid_phone_number, is_valid_wall_clock_time, schema_yaml_options,
};
pub use condition::{ConditionContext, ConditionExpr};
pub use element::{ElementKind, ElementRef, EntryStatus, ParseEntryStatusError};
pub use field_value::{
    AesopNode, CoercionError, CoercionOptions, FieldCoercionSpec, FieldValue, FieldValueError,
    RESERVED_REPLICATOR_KEYS, ReplicatorBlock, aesop_nodes_plain_text, coerce_map_with_specs,
    coerce_value_with_spec, from_json_with_spec, markdown_to_aesop_nodes,
};
pub use fieldset::Fieldset;
pub use json_schema::{
    GraphSchemaHints, compile_blueprint_to_json_schema, generate_example_frontmatter_yaml,
};
pub use seo::{
    EntrySeoSchema, GROUP_SEO_DESC_KEYS, GROUP_SEO_IMAGE_KEYS, GROUP_SEO_TITLE_KEYS,
    SeoFieldLocation, SeoFieldSlot, TOP_SEO_DESC_KEYS, TOP_SEO_IMAGE_KEYS, TOP_SEO_TITLE_KEYS,
    expand_group_field_defs, resolve_entry_seo_schema,
};
