//! Core CMS schema AST: element references, entry lifecycle statuses, and recursive `FieldValue`
//! types with Tier-1 lossless serde and Tier-2 schema-aware coercion.

pub mod element;
pub mod field_value;

pub use element::{ElementKind, ElementRef, EntryStatus, ParseEntryStatusError};
pub use field_value::{
    BardNode, CoercionError, CoercionOptions, FieldCoercionSpec, FieldValue, FieldValueError,
    ReplicatorBlock, coerce_map_with_specs, coerce_value_with_spec, from_json_with_spec,
    markdown_to_bard_nodes,
};
