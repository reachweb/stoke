//! Stoke CLI console commands (`stoke validate`, etc.).

pub mod validate;

pub use validate::{ValidateCommand, ValidateCommandReport, run_workspace_validation};
