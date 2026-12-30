//! Shared Blueprint SEO field detection & `FieldType::Group` fieldset expansion (`T10.2`, `T10.4`).
//!
//! Single source of truth consumed by both `stoke-mcp` prompts (`fill_seo_metadata`,
//! `editorial_audit`) and Control Panel / CLI SEO handlers (`ai_proposals`, `ai_actions`,
//! `ai_bulk_seo`, `stoke ai:seo-fill`) so Blueprint SEO slot resolution, `FieldType::Group`
//! `import:` expansion, and `localizable` semantics never drift across crates.

use std::collections::HashMap;
use std::sync::Arc;

use indexmap::IndexMap;

use crate::schema::{
    BlueprintFieldEntry, FieldDefinition, FieldType, FieldValue, Fieldset, MAX_NESTING_DEPTH,
    ResolvedField,
};

/// Canonical top-level Blueprint handles checked for SEO meta titles (in priority order).
pub const TOP_SEO_TITLE_KEYS: &[&str] = &["seo_meta_title", "meta_title", "seo_title"];

/// Canonical subfield handles checked inside an `seo` `FieldType::Group` for SEO meta titles.
pub const GROUP_SEO_TITLE_KEYS: &[&str] = &["seo_meta_title", "meta_title", "seo_title", "title"];

/// Canonical top-level Blueprint handles checked for SEO meta descriptions (in priority order).
pub const TOP_SEO_DESC_KEYS: &[&str] = &[
    "seo_meta_description",
    "meta_description",
    "seo_description",
];

/// Canonical subfield handles checked inside an `seo` `FieldType::Group` for SEO descriptions.
pub const GROUP_SEO_DESC_KEYS: &[&str] = &[
    "seo_meta_description",
    "meta_description",
    "seo_description",
    "description",
];

/// Canonical top-level Blueprint handles checked for SEO / OpenGraph social share images.
pub const TOP_SEO_IMAGE_KEYS: &[&str] = &["seo_image", "og_image", "meta_image"];

/// Canonical subfield handles checked inside an `seo` `FieldType::Group` for SEO share images.
pub const GROUP_SEO_IMAGE_KEYS: &[&str] = &["image", "seo_image", "og_image", "meta_image"];

/// Expands child [`FieldDefinition`]s from a `FieldType::Group`, recursively resolving nested
/// [`BlueprintFieldEntry::Import`] fieldset references with prefix composition and cycle guards.
#[must_use]
pub fn expand_group_field_defs(
    field: &FieldDefinition,
    fieldsets: &HashMap<String, Arc<Fieldset>>,
) -> Option<Vec<FieldDefinition>> {
    let raw = field.config.get("fields")?;
    let entries = serde_json::from_value::<Vec<BlueprintFieldEntry>>(raw.clone()).ok()?;
    let mut out = Vec::new();
    let mut visiting = Vec::new();
    expand_field_entries(fieldsets, &entries, "", 0, &mut visiting, &mut out);
    Some(out)
}

fn expand_field_entries(
    fieldsets: &HashMap<String, Arc<Fieldset>>,
    entries: &[BlueprintFieldEntry],
    active_prefix: &str,
    depth: usize,
    visiting: &mut Vec<String>,
    out: &mut Vec<FieldDefinition>,
) {
    if depth > MAX_NESTING_DEPTH {
        return;
    }

    for entry in entries {
        match entry {
            BlueprintFieldEntry::Inline(def) => {
                let mut cloned = def.clone();
                if !active_prefix.is_empty() {
                    cloned.handle = format!("{active_prefix}{}", cloned.handle);
                }
                out.push(cloned);
            }
            BlueprintFieldEntry::Presentation(_) => {}
            BlueprintFieldEntry::Import { import, prefix } => {
                if visiting.iter().any(|h| h == import) {
                    continue;
                }
                let Some(fieldset) = fieldsets.get(import) else {
                    continue;
                };
                let next_prefix = match prefix.as_deref().filter(|p| !p.is_empty()) {
                    Some(seg) => format!("{active_prefix}{seg}"),
                    None => active_prefix.to_owned(),
                };
                visiting.push(import.clone());
                expand_field_entries(
                    fieldsets,
                    &fieldset.fields,
                    &next_prefix,
                    depth + 1,
                    visiting,
                    out,
                );
                visiting.pop();
            }
        }
    }
}

/// Exact storage location of an entry's SEO field in frontmatter `data`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeoFieldLocation {
    /// Top-level entry field (e.g. `seo_title`, `seo_description`).
    TopLevel(String),
    /// Subfield nested inside a `FieldType::Group` map (e.g. `seo.title`, `seo.description`).
    NestedGroup {
        /// Group handle (typically `"seo"`).
        group: String,
        /// Child subfield handle inside `group`.
        subfield: String,
    },
}

impl SeoFieldLocation {
    /// Canonical dot-separated path for display and schema reporting.
    #[must_use]
    pub fn display_path(&self) -> String {
        match self {
            Self::TopLevel(handle) => handle.clone(),
            Self::NestedGroup { group, subfield } => format!("{group}.{subfield}"),
        }
    }

    /// Reads a non-empty trimmed string value from `data` at this location.
    #[must_use]
    pub fn read_non_empty_str(&self, data: &IndexMap<String, FieldValue>) -> Option<String> {
        match self {
            Self::TopLevel(handle) => match data.get(handle) {
                Some(FieldValue::String(s)) if !s.trim().is_empty() => Some(s.trim().to_owned()),
                _ => None,
            },
            Self::NestedGroup { group, subfield } => match data.get(group) {
                Some(FieldValue::Map(map)) => match map.get(subfield) {
                    Some(FieldValue::String(s)) if !s.trim().is_empty() => {
                        Some(s.trim().to_owned())
                    }
                    _ => None,
                },
                _ => None,
            },
        }
    }

    /// Writes `value` into `data` at this location, creating the parent group map if needed.
    pub fn apply_str(&self, data: &mut IndexMap<String, FieldValue>, value: String) {
        match self {
            Self::TopLevel(handle) => {
                data.insert(handle.clone(), FieldValue::String(value));
            }
            Self::NestedGroup { group, subfield } => {
                let entry = data
                    .entry(group.clone())
                    .or_insert_with(|| FieldValue::Map(IndexMap::new()));
                if let FieldValue::Map(map) = entry {
                    map.insert(subfield.clone(), FieldValue::String(value));
                } else {
                    let mut map = IndexMap::new();
                    map.insert(subfield.clone(), FieldValue::String(value));
                    *entry = FieldValue::Map(map);
                }
            }
        }
    }
}

/// Resolved SEO field slot combining storage location, schema declaration status, and localization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeoFieldSlot {
    /// Target frontmatter location (top-level or nested `seo` group subfield).
    pub location: SeoFieldLocation,
    /// `true` when explicitly declared on the resolved Blueprint (or an imported fieldset inside
    /// its `seo` group); `false` when inferred only from existing entry frontmatter keys.
    pub declared_in_blueprint: bool,
    /// Whether this field is localizable (`true` when the field or its parent `seo` group sets
    /// `localizable: true`, or when defaulted for schemaless title/description fields).
    pub localizable: bool,
}

/// Resolved Blueprint / frontmatter SEO field layout for an entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntrySeoSchema {
    /// Whether a Blueprint was resolved for the entry.
    pub has_blueprint: bool,
    /// Whether the Blueprint declares an `seo` `FieldType::Group`.
    pub has_seo_group_in_blueprint: bool,
    /// Resolved title slot (explicit Blueprint declaration preferred; falls back to existing data
    /// keys only when `include_data_fallback` is requested or no Blueprint exists).
    pub title: Option<SeoFieldSlot>,
    /// Resolved meta description slot.
    pub description: Option<SeoFieldSlot>,
    /// Resolved social/OG share image slot.
    pub image: Option<SeoFieldSlot>,
}

impl EntrySeoSchema {
    /// Returns `true` when any SEO field or `seo` group is explicitly declared on the Blueprint.
    #[must_use]
    pub fn schema_has_seo_fields(&self) -> bool {
        self.has_seo_group_in_blueprint
            || self
                .title
                .as_ref()
                .is_some_and(|s| s.declared_in_blueprint)
            || self
                .description
                .as_ref()
                .is_some_and(|s| s.declared_in_blueprint)
            || self
                .image
                .as_ref()
                .is_some_and(|s| s.declared_in_blueprint)
    }
}

/// Resolves an entry's SEO title, description, and image slots against resolved Blueprint fields
/// (expanding `FieldType::Group` `import:` fieldsets) and optional frontmatter key fallbacks.
///
/// - When `allow_data_fallback_with_blueprint` is `false` (strict write mode for CP/CLI bulk SEO
///   and proposal approval), undeclared slots on a resolved Blueprint return `None` so callers
///   never write unknown keys that fail Blueprint validation; schemaless entries
///   (`resolved_fields.is_none()`) still fall back to existing keys and canonical defaults.
/// - When `allow_data_fallback_with_blueprint` is `true` (inspection mode for MCP prompts),
///   existing frontmatter keys are still surfaced with `declared_in_blueprint: false` even when
///   the Blueprint omits them.
#[must_use]
pub fn resolve_entry_seo_schema(
    resolved_fields: Option<&[ResolvedField]>,
    fieldsets: &HashMap<String, Arc<Fieldset>>,
    entry_data: &IndexMap<String, FieldValue>,
    allow_data_fallback_with_blueprint: bool,
) -> EntrySeoSchema {
    let has_blueprint = resolved_fields.is_some();
    let fields_slice = resolved_fields.unwrap_or(&[]);

    let seo_group_field = fields_slice
        .iter()
        .find(|rf| rf.field.handle == "seo" && rf.field.field_type == FieldType::Group);
    let seo_group_localizable = seo_group_field.is_some_and(|rf| rf.field.localizable);
    let seo_group_subfields: Option<Vec<(String, bool)>> = seo_group_field
        .and_then(|rf| expand_group_field_defs(&rf.field, fieldsets))
        .map(|defs| {
            defs.into_iter()
                .map(|def| (def.handle, seo_group_localizable || def.localizable))
                .collect()
        });

    let detect_slot = |top_keys: &[&str],
                       group_keys: &[&str],
                       default_localizable: bool,
                       default_schemaless_top: Option<&str>|
     -> Option<SeoFieldSlot> {
        // 1. Explicit Blueprint top-level field.
        for &key in top_keys {
            if let Some(rf) = fields_slice
                .iter()
                .find(|rf| rf.field.field_type != FieldType::Group && rf.field.handle == key)
            {
                return Some(SeoFieldSlot {
                    location: SeoFieldLocation::TopLevel(key.to_owned()),
                    declared_in_blueprint: true,
                    localizable: rf.field.localizable,
                });
            }
        }
        // 2. Explicit Blueprint `seo` group subfield (including expanded `import:` fieldsets).
        if let Some(ref subfields) = seo_group_subfields {
            for &key in group_keys {
                if let Some((_, is_loc)) = subfields.iter().find(|(s, _)| s == key) {
                    return Some(SeoFieldSlot {
                        location: SeoFieldLocation::NestedGroup {
                            group: "seo".to_owned(),
                            subfield: key.to_owned(),
                        },
                        declared_in_blueprint: true,
                        localizable: *is_loc,
                    });
                }
            }
        }

        if has_blueprint && !allow_data_fallback_with_blueprint {
            return None;
        }

        // 3. Existing data keys on entry (top-level or nested `seo` map).
        for &key in top_keys {
            if entry_data.contains_key(key) {
                return Some(SeoFieldSlot {
                    location: SeoFieldLocation::TopLevel(key.to_owned()),
                    declared_in_blueprint: false,
                    localizable: default_localizable,
                });
            }
        }
        if let Some(FieldValue::Map(seo_map)) = entry_data.get("seo") {
            for &key in group_keys {
                if seo_map.contains_key(key) {
                    return Some(SeoFieldSlot {
                        location: SeoFieldLocation::NestedGroup {
                            group: "seo".to_owned(),
                            subfield: key.to_owned(),
                        },
                        declared_in_blueprint: false,
                        localizable: default_localizable,
                    });
                }
            }
        }

        // 4. Canonical top-level fallback strictly for schemaless entries.
        if !has_blueprint
            && let Some(default_key) = default_schemaless_top
        {
            return Some(SeoFieldSlot {
                location: SeoFieldLocation::TopLevel(default_key.to_owned()),
                declared_in_blueprint: false,
                localizable: default_localizable,
            });
        }

        None
    };

    let title = detect_slot(
        TOP_SEO_TITLE_KEYS,
        GROUP_SEO_TITLE_KEYS,
        true,
        Some("seo_title"),
    );
    let description = detect_slot(
        TOP_SEO_DESC_KEYS,
        GROUP_SEO_DESC_KEYS,
        true,
        Some("seo_description"),
    );
    let image = detect_slot(TOP_SEO_IMAGE_KEYS, GROUP_SEO_IMAGE_KEYS, false, None);

    EntrySeoSchema {
        has_blueprint,
        has_seo_group_in_blueprint: seo_group_field.is_some(),
        title,
        description,
        image,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn text_field(handle: &str, localizable: bool) -> FieldDefinition {
        FieldDefinition {
            handle: handle.to_owned(),
            display: handle.to_owned(),
            field_type: FieldType::Text,
            instructions: None,
            required: false,
            localizable,
            width: 100,
            default: None,
            validate: Vec::new(),
            show_when: None,
            hide_when: None,
            config: IndexMap::new(),
        }
    }

    #[test]
    fn expands_imported_fieldset_inside_seo_group_with_prefix_and_cycle_guard() {
        let mut fieldsets: HashMap<String, Arc<Fieldset>> = HashMap::new();
        fieldsets.insert(
            "seo_fields".to_owned(),
            Arc::new(Fieldset {
                handle: "seo_fields".to_owned(),
                title: "SEO Fields".to_owned(),
                description: None,
                icon: None,
                fields: vec![
                    BlueprintFieldEntry::Inline(text_field("title", true)),
                    BlueprintFieldEntry::Inline(text_field("description", false)),
                    // Recursive self-import must terminate safely without stack overflow.
                    BlueprintFieldEntry::Import {
                        import: "seo_fields".to_owned(),
                        prefix: Some("loop_".to_owned()),
                    },
                ],
            }),
        );

        let mut group_config = IndexMap::new();
        group_config.insert(
            "fields".to_owned(),
            json!([{ "import": "seo_fields", "prefix": "meta_" }]),
        );
        let seo_group = ResolvedField {
            section: "seo".to_owned(),
            placement: crate::schema::SectionPlacement::Sidebar,
            field: FieldDefinition {
                handle: "seo".to_owned(),
                display: "SEO".to_owned(),
                field_type: FieldType::Group,
                instructions: None,
                required: false,
                localizable: false,
                width: 100,
                default: None,
                validate: Vec::new(),
                show_when: None,
                hide_when: None,
                config: group_config,
            },
            source: "test".to_owned(),
        };

        let resolved = vec![seo_group];
        let schema = resolve_entry_seo_schema(Some(&resolved), &fieldsets, &IndexMap::new(), false);
        assert!(schema.has_blueprint);
        assert!(schema.has_seo_group_in_blueprint);
        assert!(schema.schema_has_seo_fields());
        assert_eq!(
            schema.title,
            Some(SeoFieldSlot {
                location: SeoFieldLocation::NestedGroup {
                    group: "seo".to_owned(),
                    subfield: "meta_title".to_owned(),
                },
                declared_in_blueprint: true,
                localizable: true,
            })
        );
        assert_eq!(
            schema.description,
            Some(SeoFieldSlot {
                location: SeoFieldLocation::NestedGroup {
                    group: "seo".to_owned(),
                    subfield: "meta_description".to_owned(),
                },
                declared_in_blueprint: true,
                localizable: false,
            })
        );
    }

    #[test]
    fn strict_mode_returns_none_for_undeclared_seo_slots_on_blueprint() {
        let resolved = vec![ResolvedField {
            section: "main".to_owned(),
            placement: crate::schema::SectionPlacement::Main,
            field: text_field("title", true),
            source: "test".to_owned(),
        }];
        let mut data = IndexMap::new();
        data.insert(
            "seo_title".to_owned(),
            FieldValue::String("Stray frontmatter SEO".to_owned()),
        );

        let strict = resolve_entry_seo_schema(Some(&resolved), &HashMap::new(), &data, false);
        assert!(strict.title.is_none());
        assert!(strict.description.is_none());
        assert!(!strict.schema_has_seo_fields());

        let inspect = resolve_entry_seo_schema(Some(&resolved), &HashMap::new(), &data, true);
        assert_eq!(
            inspect.title.as_ref().map(|s| (&s.location, s.declared_in_blueprint)),
            Some((&SeoFieldLocation::TopLevel("seo_title".to_owned()), false))
        );
        assert!(!inspect.schema_has_seo_fields());
    }

    #[test]
    fn schemaless_fallback_uses_existing_keys_and_canonical_defaults() {
        let mut data = IndexMap::new();
        data.insert(
            "meta_title".to_owned(),
            FieldValue::String("Custom title".to_owned()),
        );
        let schema = resolve_entry_seo_schema(None, &HashMap::new(), &data, false);
        assert!(!schema.has_blueprint);
        assert_eq!(
            schema.title.as_ref().map(|s| &s.location),
            Some(&SeoFieldLocation::TopLevel("meta_title".to_owned()))
        );
        assert_eq!(
            schema.description.as_ref().map(|s| &s.location),
            Some(&SeoFieldLocation::TopLevel("seo_description".to_owned()))
        );
    }
}
