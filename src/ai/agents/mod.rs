//! Specialized `laravel::ai::Agent` implementations for Stoke CMS editorial workflows.

pub mod seo;
pub mod translator;

pub use seo::{
    GeneratedSeoMeta, SeoAssistantAgent, SeoGenerationResult, generate_seo_meta_for_entry,
};
pub use translator::{
    TranslatedEntryPatch, TranslationValidationResult, TranslatorAgent,
    apply_translated_patch_to_entry_input, extract_localizable_source,
    translate_entry_with_validation,
};
