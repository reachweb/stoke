//! Runtime Blueprint validation and structured field-path diagnostics.

pub mod diagnostic;
pub mod validator;

pub use diagnostic::{
    DiagnosticCategory, DiagnosticSeverity, MAX_ACTUAL_SUMMARY_CHARS, ValidationDiagnostic,
    join_field_path, join_index_path, summarize_field_value, truncate_actual,
};
pub use validator::{
    AssetInfo, ReferentialLookup, ValidationContext, validate_data, validate_value,
};
