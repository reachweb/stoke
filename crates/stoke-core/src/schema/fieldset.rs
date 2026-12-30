//! Reusable YAML Fieldset schema definitions (`fieldsets/*.yaml`).
//!
//! Fieldsets hold reusable lists of [`BlueprintFieldEntry`] definitions (inline fields and nested
//! `import:` directives) that are flattened into Blueprints and Blocks at resolution time with
//! optional left-to-right prefix composition.

use serde::{Deserialize, Serialize};

use crate::schema::blueprint::{
    BlueprintError, BlueprintFieldEntry, MAX_SCHEMA_YAML_BYTES, schema_yaml_options,
    validate_field_entries, validate_handle,
};

/// A reusable collection of Blueprint fields loaded from `fieldsets/<handle>.yaml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fieldset {
    /// Unique snake_case handle matching `^[a-z0-9_]+$`.
    pub handle: String,
    /// Human-readable display title shown in the Control Panel.
    pub title: String,
    /// Optional editorial description for authors and MCP schema docs.
    #[serde(default)]
    pub description: Option<String>,
    /// Optional Control Panel icon identifier (e.g. `"share-2"`), omitted from YAML when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// Ordered field entries (inline definitions and nested fieldset imports).
    #[serde(default)]
    pub fields: Vec<BlueprintFieldEntry>,
}

impl Fieldset {
    /// Parses and validates a [`Fieldset`] from a raw YAML 1.2 string.
    ///
    /// Enforces [`MAX_SCHEMA_YAML_BYTES`], parses under [`schema_yaml_options()`] (strict YAML 1.2
    /// booleans, zero anchors/aliases, duplicate-key rejection), and validates the fieldset handle
    /// plus every nested field entry's handle, prefix, width, regex, and config structure.
    pub fn from_yaml_str(yaml: &str) -> Result<Self, BlueprintError> {
        if yaml.len() > MAX_SCHEMA_YAML_BYTES {
            return Err(BlueprintError::FileTooLarge {
                path: None,
                size: yaml.len(),
                limit: MAX_SCHEMA_YAML_BYTES,
            });
        }
        let cleaned = yaml.strip_prefix('\u{FEFF}').unwrap_or(yaml);
        let fieldset: Self = serde_saphyr::from_str_with_options(cleaned, schema_yaml_options())
            .map_err(|source| BlueprintError::YamlParse {
                path: None,
                source: Box::new(source),
            })?;
        fieldset.validate_syntax()?;
        Ok(fieldset)
    }

    /// Validates this fieldset's own handle and field entries (without resolving external imports).
    pub(crate) fn validate_syntax(&self) -> Result<(), BlueprintError> {
        validate_handle("fieldset", &self.handle)?;
        validate_field_entries(&self.fields, 0)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::blueprint::{FieldType, ValidationRule};
    use crate::schema::condition::ConditionExpr;
    use crate::schema::field_value::FieldValue;

    #[test]
    fn parses_valid_fieldset_with_nested_import_and_conditions() {
        let yaml = r#"
handle: seo
title: SEO Settings
description: Reusable search metadata
fields:
  - handle: title
    display: Meta Title
    type: text
    localizable: true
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
    hide_when:
      equals:
        field: noindex
        value: true
    validate:
      - rule: url
  - import: social_meta
    prefix: og_
"#;
        let fs = Fieldset::from_yaml_str(yaml).unwrap();
        assert_eq!(fs.handle, "seo");
        assert_eq!(fs.title, "SEO Settings");
        assert_eq!(fs.description.as_deref(), Some("Reusable search metadata"));
        assert_eq!(fs.fields.len(), 4);

        match &fs.fields[0] {
            BlueprintFieldEntry::Inline(f) => {
                assert_eq!(f.handle, "title");
                assert_eq!(f.field_type, FieldType::Text);
                assert!(f.localizable);
                assert_eq!(f.width, 100);
                assert_eq!(f.validate, vec![ValidationRule::MaxLength { value: 60 }]);
            }
            BlueprintFieldEntry::Import { .. } | BlueprintFieldEntry::Presentation(_) => {
                panic!("expected inline field")
            }
        }

        match &fs.fields[1] {
            BlueprintFieldEntry::Inline(f) => {
                assert_eq!(f.default, Some(FieldValue::Bool(false)));
            }
            BlueprintFieldEntry::Import { .. } | BlueprintFieldEntry::Presentation(_) => {
                panic!("expected inline field")
            }
        }

        match &fs.fields[2] {
            BlueprintFieldEntry::Inline(f) => {
                assert_eq!(
                    f.hide_when,
                    Some(ConditionExpr::Equals {
                        field: "noindex".into(),
                        value: serde_json::json!(true),
                    })
                );
            }
            BlueprintFieldEntry::Import { .. } | BlueprintFieldEntry::Presentation(_) => {
                panic!("expected inline field")
            }
        }

        assert_eq!(
            fs.fields[3],
            BlueprintFieldEntry::Import {
                import: "social_meta".into(),
                prefix: Some("og_".into()),
            }
        );
    }

    #[test]
    fn icon_round_trips_and_stays_out_of_yaml_when_unset() {
        let with_icon =
            Fieldset::from_yaml_str("handle: social\ntitle: Social\nicon: share-2\nfields: []\n")
                .unwrap();
        assert_eq!(with_icon.icon.as_deref(), Some("share-2"));
        let yaml = serde_saphyr::to_string(&with_icon).unwrap();
        assert_eq!(Fieldset::from_yaml_str(&yaml).unwrap(), with_icon);

        let without = Fieldset::from_yaml_str("handle: social\ntitle: Social\nfields: []\n").unwrap();
        assert_eq!(without.icon, None);
        assert!(!serde_saphyr::to_string(&without).unwrap().contains("icon"));
    }

    #[test]
    fn normalizes_empty_import_prefix_to_none() {
        let yaml = r#"
handle: wrapper
title: Wrapper
fields:
  - import: child
    prefix: ""
"#;
        let fs = Fieldset::from_yaml_str(yaml).unwrap();
        assert_eq!(
            fs.fields[0],
            BlueprintFieldEntry::Import {
                import: "child".into(),
                prefix: None,
            }
        );
    }

    #[test]
    fn rejects_invalid_handle_prefix_width_regex_and_oversized_yaml() {
        // Invalid fieldset handle (hyphen not allowed).
        let bad_handle = "handle: bad-handle\ntitle: Bad\nfields: []\n";
        assert!(matches!(
            Fieldset::from_yaml_str(bad_handle),
            Err(BlueprintError::InvalidHandle {
                kind: "fieldset",
                ..
            })
        ));

        // Invalid import prefix (contains dot).
        let bad_prefix = "handle: ok\ntitle: OK\nfields:\n  - import: child\n    prefix: bad.prefix\n";
        assert!(matches!(
            Fieldset::from_yaml_str(bad_prefix),
            Err(BlueprintError::InvalidPrefix { .. })
        ));

        // Invalid width (42 not in [25, 33, 50, 66, 75, 100]).
        let bad_width = r#"
handle: ok
title: OK
fields:
  - handle: title
    display: Title
    type: text
    width: 42
"#;
        assert!(matches!(
            Fieldset::from_yaml_str(bad_width),
            Err(BlueprintError::InvalidWidth { width: 42, .. })
        ));

        // Invalid regex pattern.
        let bad_regex = r#"
handle: ok
title: OK
fields:
  - handle: code
    display: Code
    type: text
    validate:
      - rule: regex
        pattern: "[unclosed"
"#;
        assert!(matches!(
            Fieldset::from_yaml_str(bad_regex),
            Err(BlueprintError::InvalidRegex { .. })
        ));

        // Oversized input.
        let oversized = format!(
            "handle: big\ntitle: Big\ndescription: {}\n",
            "a".repeat(MAX_SCHEMA_YAML_BYTES + 1)
        );
        assert!(matches!(
            Fieldset::from_yaml_str(&oversized),
            Err(BlueprintError::FileTooLarge {
                limit: MAX_SCHEMA_YAML_BYTES,
                ..
            })
        ));
    }

    #[test]
    fn rejects_unknown_keys_and_malformed_inline_fields_clearly() {
        let unknown_top = "handle: seo\ntitle: SEO\nextra_field: 123\n";
        assert!(matches!(
            Fieldset::from_yaml_str(unknown_top),
            Err(BlueprintError::YamlParse { .. })
        ));

        // Typo on an inline field should surface the exact unknown field name, not a generic untagged error.
        let typo_inline = r#"
handle: seo
title: SEO
fields:
  - handle: title
    display: Title
    type: text
    requried: true
"#;
        let err = Fieldset::from_yaml_str(typo_inline).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("requried"),
            "expected error to mention typo 'requried', got: {msg}"
        );

        // Unknown field on an import entry should also fail loudly.
        let typo_import = r#"
handle: seo
title: SEO
fields:
  - import: other
    prefix: foo_
    extra: true
"#;
        let err = Fieldset::from_yaml_str(typo_import).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("extra"),
            "expected error to mention unknown import key 'extra', got: {msg}"
        );
    }

    #[test]
    fn rejects_anchors_bombs_merge_keys_non_finite_floats_and_preserves_yaml11_traps() {
        // 1. Simple anchor / alias rejected (`max_anchors: 0`).
        let simple_anchor = r#"
handle: anchored
title: &t Anchored
description: *t
fields: []
"#;
        assert!(matches!(
            Fieldset::from_yaml_str(simple_anchor),
            Err(BlueprintError::YamlParse { .. })
        ));

        // 2. Billion-laughs anchor bomb rejected.
        let bomb = r#"
handle: bomb
title: Bomb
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
            Fieldset::from_yaml_str(bomb),
            Err(BlueprintError::YamlParse { .. })
        ));

        // 3. YAML merge key (`<<`) rejected.
        let merge_key = r#"
handle: merged
title: Merged
fields:
  - handle: payload
    display: Payload
    type: text
    config:
      <<:
        a: 1
"#;
        assert!(matches!(
            Fieldset::from_yaml_str(merge_key),
            Err(BlueprintError::YamlParse { .. })
        ));

        // 4. Non-finite float (`.nan`) rejected.
        let nan_float = r#"
handle: nan_test
title: NaN Test
fields:
  - handle: score
    display: Score
    type: number
    default: .nan
"#;
        assert!(matches!(
            Fieldset::from_yaml_str(nan_float),
            Err(BlueprintError::YamlParse { .. })
        ));

        // 5. YAML 1.1 trap strings preserved as strings.
        let traps = r#"
handle: traps
title: Trap Strings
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
        let fs = Fieldset::from_yaml_str(traps).unwrap();
        let BlueprintFieldEntry::Inline(field) = &fs.fields[0] else {
            panic!("expected inline field");
        };
        assert_eq!(field.default, Some(FieldValue::String("NO".into())));
        assert_eq!(field.config.get("flag_yes"), Some(&serde_json::json!("yes")));
        assert_eq!(field.config.get("flag_no"), Some(&serde_json::json!("no")));
        assert_eq!(field.config.get("power_on"), Some(&serde_json::json!("on")));
        assert_eq!(field.config.get("power_off"), Some(&serde_json::json!("off")));
        assert_eq!(
            field.config.get("postal_code"),
            Some(&serde_json::json!("02138"))
        );
        assert_eq!(field.config.get("sku"), Some(&serde_json::json!("1_000")));
        assert_eq!(
            field.config.get("actual_bool"),
            Some(&serde_json::json!(true))
        );
    }
}
