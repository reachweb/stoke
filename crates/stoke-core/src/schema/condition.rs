//! Declarative conditional visibility expressions (`show_when` / `hide_when`) for Blueprint fields.
//!
//! Evaluates strict, PHP-free conditional rules against [`FieldValue`] maps using a two-scope
//! [`ConditionContext`] (`root` and `local`), and supports automatic first-segment prefix
//! rewriting during `import:` fieldset expansion while preserving explicit `root.<path>` escapes.

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::schema::field_value::FieldValue;

/// Two-scope evaluation context for [`ConditionExpr`].
///
/// - `root` is always the entry/global/term top-level data map (targeted by `"root.<path>"`).
/// - `local` is the immediate enclosing scope (identical to `root` for top-level fields, the
///   group `Map` for `group` children, or the block/set `values` map inside `replicator`/`aesop`).
#[derive(Debug, Clone, Copy)]
pub struct ConditionContext<'a> {
    /// Entry, global, or term root data map.
    pub root: &'a IndexMap<String, FieldValue>,
    /// Immediate enclosing scope data map.
    pub local: &'a IndexMap<String, FieldValue>,
}

/// Declarative boolean expression controlling Blueprint field visibility (`show_when` / `hide_when`).
///
/// Uses externally tagged snake_case serialization so YAML rules remain concise and readable:
///
/// ```yaml
/// show_when:
///   equals:
///     field: kind
///     value: external
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ConditionExpr {
    /// True iff the resolved field value strictly equals `value`.
    Equals {
        /// Dot-separated field path (optional `"root."` prefix to target root scope).
        field: String,
        /// Expected JSON value compared with strict typing via [`FieldValue::matches_json_value`].
        value: Value,
    },
    /// True iff the resolved field value does not strictly equal `value`.
    NotEquals {
        /// Dot-separated field path (optional `"root."` prefix to target root scope).
        field: String,
        /// Disallowed JSON value compared with strict typing via [`FieldValue::matches_json_value`].
        value: Value,
    },
    /// True iff the resolved field exists and satisfies [`FieldValue::is_truthy`].
    Truthy {
        /// Dot-separated field path (optional `"root."` prefix to target root scope).
        field: String,
    },
    /// True iff the resolved field value (or any element of a `FieldValue::List`) matches any entry
    /// in `values`. Always `false` when `values` is empty.
    In {
        /// Dot-separated field path (optional `"root."` prefix to target root scope).
        field: String,
        /// Candidate JSON values.
        values: Vec<Value>,
    },
    /// Logical conjunction (`true` if `conditions` is empty).
    All {
        /// Child conditions that must all evaluate to `true`.
        conditions: Vec<ConditionExpr>,
    },
    /// Logical disjunction (`false` if `conditions` is empty).
    Any {
        /// Child conditions where at least one must evaluate to `true`.
        conditions: Vec<ConditionExpr>,
    },
    /// Logical negation of an inner condition.
    Not(Box<ConditionExpr>),
}

impl ConditionExpr {
    /// Evaluates this condition against a single top-level data map (`root == local == data`).
    #[must_use]
    pub fn evaluate(&self, data: &IndexMap<String, FieldValue>) -> bool {
        self.evaluate_in(&ConditionContext {
            root: data,
            local: data,
        })
    }

    /// Evaluates this condition within an explicit [`ConditionContext`] supporting both local
    /// sibling lookups and `"root.<path>"` escapes.
    #[must_use]
    pub fn evaluate_in(&self, ctx: &ConditionContext<'_>) -> bool {
        match self {
            Self::Equals { field, value } => resolve_path(ctx, field)
                .unwrap_or(&FieldValue::Null)
                .matches_json_value(value),
            Self::NotEquals { field, value } => !resolve_path(ctx, field)
                .unwrap_or(&FieldValue::Null)
                .matches_json_value(value),
            Self::Truthy { field } => resolve_path(ctx, field).is_some_and(FieldValue::is_truthy),
            Self::In { field, values } => {
                if values.is_empty() {
                    return false;
                }
                let resolved = resolve_path(ctx, field).unwrap_or(&FieldValue::Null);
                match resolved {
                    FieldValue::List(items) => items
                        .iter()
                        .any(|item| values.iter().any(|v| item.matches_json_value(v))),
                    scalar => values.iter().any(|v| scalar.matches_json_value(v)),
                }
            }
            Self::All { conditions } => conditions.iter().all(|cond| cond.evaluate_in(ctx)),
            Self::Any { conditions } => conditions.iter().any(|cond| cond.evaluate_in(ctx)),
            Self::Not(inner) => !inner.evaluate_in(ctx),
        }
    }

    /// Recursively rewrites every scope-relative leaf field path by prepending `prefix` to ONLY
    /// its first dot-separated segment, leaving explicit `"root.<path>"` references untouched.
    ///
    /// Returns an unchanged clone when `prefix` is empty.
    #[must_use]
    pub fn with_prefix(&self, prefix: &str) -> Self {
        if prefix.is_empty() {
            return self.clone();
        }
        match self {
            Self::Equals { field, value } => Self::Equals {
                field: prefix_field_path(field, prefix),
                value: value.clone(),
            },
            Self::NotEquals { field, value } => Self::NotEquals {
                field: prefix_field_path(field, prefix),
                value: value.clone(),
            },
            Self::Truthy { field } => Self::Truthy {
                field: prefix_field_path(field, prefix),
            },
            Self::In { field, values } => Self::In {
                field: prefix_field_path(field, prefix),
                values: values.clone(),
            },
            Self::All { conditions } => Self::All {
                conditions: conditions.iter().map(|c| c.with_prefix(prefix)).collect(),
            },
            Self::Any { conditions } => Self::Any {
                conditions: conditions.iter().map(|c| c.with_prefix(prefix)).collect(),
            },
            Self::Not(inner) => Self::Not(Box::new(inner.with_prefix(prefix))),
        }
    }
}

fn resolve_path<'a>(ctx: &ConditionContext<'a>, path: &str) -> Option<&'a FieldValue> {
    if path.is_empty() {
        return None;
    }
    if let Some(rest) = path.strip_prefix("root.") {
        lookup_dot_path(ctx.root, rest)
    } else {
        lookup_dot_path(ctx.local, path)
    }
}

fn lookup_dot_path<'a>(
    map: &'a IndexMap<String, FieldValue>,
    path: &str,
) -> Option<&'a FieldValue> {
    let mut segments = path.split('.');
    let first = segments.next()?;
    if first.is_empty() {
        return None;
    }
    let mut current = map.get(first)?;
    for segment in segments {
        if segment.is_empty() {
            return None;
        }
        match current {
            FieldValue::Map(nested) => {
                current = nested.get(segment)?;
            }
            _ => return None,
        }
    }
    Some(current)
}

fn prefix_field_path(path: &str, prefix: &str) -> String {
    if prefix.is_empty() || path.is_empty() || path.starts_with("root.") {
        return path.to_owned();
    }
    match path.split_once('.') {
        Some((first, rest)) => format!("{prefix}{first}.{rest}"),
        None => format!("{prefix}{path}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{NaiveDate, TimeZone, Utc};
    use serde_json::json;

    fn sample_data() -> IndexMap<String, FieldValue> {
        let mut og = IndexMap::new();
        og.insert(
            "image".to_owned(),
            FieldValue::String("og/share.png".to_owned()),
        );
        og.insert("empty_str".to_owned(), FieldValue::String(String::new()));

        let mut root = IndexMap::new();
        root.insert("kind".to_owned(), FieldValue::String("external".to_owned()));
        root.insert("featured".to_owned(), FieldValue::Bool(true));
        root.insert("noindex".to_owned(), FieldValue::Bool(false));
        root.insert("count".to_owned(), FieldValue::Integer(42));
        root.insert("zero".to_owned(), FieldValue::Integer(0));
        root.insert("zero_str".to_owned(), FieldValue::String("0".to_owned()));
        root.insert(
            "false_str".to_owned(),
            FieldValue::String("false".to_owned()),
        );
        root.insert(
            "publish_date".to_owned(),
            FieldValue::Date(NaiveDate::from_ymd_opt(2026, 12, 1).unwrap()),
        );
        root.insert(
            "published_at".to_owned(),
            FieldValue::DateTime(Utc.with_ymd_and_hms(2026, 12, 1, 14, 30, 0).unwrap()),
        );
        root.insert(
            "channels".to_owned(),
            FieldValue::List(vec![
                FieldValue::String("web".to_owned()),
                FieldValue::String("rss".to_owned()),
            ]),
        );
        root.insert("empty_list".to_owned(), FieldValue::List(Vec::new()));
        root.insert("og".to_owned(), FieldValue::Map(og));
        root.insert("explicit_null".to_owned(), FieldValue::Null);
        root
    }

    #[test]
    fn evaluates_equals_and_not_equals_with_strict_typing() {
        let data = sample_data();

        assert!(
            ConditionExpr::Equals {
                field: "kind".into(),
                value: json!("external"),
            }
            .evaluate(&data)
        );
        assert!(
            !ConditionExpr::Equals {
                field: "kind".into(),
                value: json!("internal"),
            }
            .evaluate(&data)
        );
        assert!(
            ConditionExpr::NotEquals {
                field: "kind".into(),
                value: json!("internal"),
            }
            .evaluate(&data)
        );

        // Strict typing: no implicit string/number/bool coercion.
        assert!(
            !ConditionExpr::Equals {
                field: "count".into(),
                value: json!("42"),
            }
            .evaluate(&data)
        );
        assert!(
            ConditionExpr::Equals {
                field: "count".into(),
                value: json!(42),
            }
            .evaluate(&data)
        );
        assert!(
            ConditionExpr::Equals {
                field: "count".into(),
                value: json!(42.0),
            }
            .evaluate(&data)
        );
        assert!(
            !ConditionExpr::Equals {
                field: "featured".into(),
                value: json!(1),
            }
            .evaluate(&data)
        );

        // Missing field normalizes to Null.
        assert!(
            ConditionExpr::Equals {
                field: "does_not_exist".into(),
                value: json!(null),
            }
            .evaluate(&data)
        );
        assert!(
            ConditionExpr::NotEquals {
                field: "does_not_exist".into(),
                value: json!(true),
            }
            .evaluate(&data)
        );

        // Date and DateTime strict matching (Z and +00:00 equivalent).
        assert!(
            ConditionExpr::Equals {
                field: "publish_date".into(),
                value: json!("2026-12-01"),
            }
            .evaluate(&data)
        );
        assert!(
            ConditionExpr::Equals {
                field: "published_at".into(),
                value: json!("2026-12-01T14:30:00+00:00"),
            }
            .evaluate(&data)
        );
    }

    #[test]
    fn evaluates_truthy_without_php_coercion() {
        let data = sample_data();

        assert!(ConditionExpr::Truthy { field: "featured".into() }.evaluate(&data));
        assert!(!ConditionExpr::Truthy { field: "noindex".into() }.evaluate(&data));
        assert!(ConditionExpr::Truthy { field: "count".into() }.evaluate(&data));
        assert!(!ConditionExpr::Truthy { field: "zero".into() }.evaluate(&data));
        // Non-empty strings "0" and "false" are strictly truthy.
        assert!(ConditionExpr::Truthy { field: "zero_str".into() }.evaluate(&data));
        assert!(ConditionExpr::Truthy { field: "false_str".into() }.evaluate(&data));
        assert!(!ConditionExpr::Truthy { field: "empty_list".into() }.evaluate(&data));
        assert!(ConditionExpr::Truthy { field: "channels".into() }.evaluate(&data));
        assert!(!ConditionExpr::Truthy { field: "explicit_null".into() }.evaluate(&data));
        assert!(!ConditionExpr::Truthy { field: "missing".into() }.evaluate(&data));
        assert!(ConditionExpr::Truthy { field: "og.image".into() }.evaluate(&data));
        assert!(!ConditionExpr::Truthy { field: "og.empty_str".into() }.evaluate(&data));
        assert!(!ConditionExpr::Truthy { field: "kind.not_a_map".into() }.evaluate(&data));
    }

    #[test]
    fn evaluates_in_for_scalars_lists_missing_and_empty_candidates() {
        let data = sample_data();

        // Scalar match.
        assert!(
            ConditionExpr::In {
                field: "kind".into(),
                values: vec![json!("internal"), json!("external")],
            }
            .evaluate(&data)
        );
        // Empty candidate list is always false.
        assert!(
            !ConditionExpr::In {
                field: "kind".into(),
                values: vec![],
            }
            .evaluate(&data)
        );
        // List intersection (checkboxes / multi-select).
        assert!(
            ConditionExpr::In {
                field: "channels".into(),
                values: vec![json!("newsletter"), json!("rss")],
            }
            .evaluate(&data)
        );
        assert!(
            !ConditionExpr::In {
                field: "channels".into(),
                values: vec![json!("newsletter"), json!("email")],
            }
            .evaluate(&data)
        );
        // Missing field normalizes to Null.
        assert!(
            ConditionExpr::In {
                field: "missing".into(),
                values: vec![json!(null), json!("other")],
            }
            .evaluate(&data)
        );
    }

    #[test]
    fn evaluates_all_any_not_and_dual_scope_root_escape() {
        let root = sample_data();
        let mut local = IndexMap::new();
        local.insert("cta_label".to_owned(), FieldValue::String("Read More".into()));
        local.insert("featured".to_owned(), FieldValue::Bool(false));

        let ctx = ConditionContext {
            root: &root,
            local: &local,
        };

        // Local lookup sees local `featured: false`, while `root.featured` sees root `true`.
        assert!(
            ConditionExpr::Equals {
                field: "featured".into(),
                value: json!(false),
            }
            .evaluate_in(&ctx)
        );
        assert!(
            ConditionExpr::Equals {
                field: "root.featured".into(),
                value: json!(true),
            }
            .evaluate_in(&ctx)
        );

        // Nested All / Any / Not combinators.
        let expr = ConditionExpr::All {
            conditions: vec![
                ConditionExpr::Truthy {
                    field: "cta_label".into(),
                },
                ConditionExpr::Any {
                    conditions: vec![
                        ConditionExpr::Equals {
                            field: "root.kind".into(),
                            value: json!("internal"),
                        },
                        ConditionExpr::Not(Box::new(ConditionExpr::Equals {
                            field: "root.featured".into(),
                            value: json!(false),
                        })),
                    ],
                },
            ],
        };
        assert!(expr.evaluate_in(&ctx));

        // Empty All is true; empty Any is false.
        assert!(ConditionExpr::All { conditions: vec![] }.evaluate_in(&ctx));
        assert!(!ConditionExpr::Any { conditions: vec![] }.evaluate_in(&ctx));
    }

    #[test]
    fn with_prefix_rewrites_first_segment_only_and_preserves_root_escape() {
        let expr = ConditionExpr::All {
            conditions: vec![
                ConditionExpr::Equals {
                    field: "noindex".into(),
                    value: json!(false),
                },
                ConditionExpr::Truthy {
                    field: "og.image".into(),
                },
                ConditionExpr::Not(Box::new(ConditionExpr::Equals {
                    field: "root.featured".into(),
                    value: json!(false),
                })),
                ConditionExpr::In {
                    field: "tags".into(),
                    values: vec![json!("rust")],
                },
            ],
        };

        // Empty prefix is an exact clone.
        assert_eq!(expr.with_prefix(""), expr);

        let rewritten = expr.with_prefix("seo_");
        let expected = ConditionExpr::All {
            conditions: vec![
                ConditionExpr::Equals {
                    field: "seo_noindex".into(),
                    value: json!(false),
                },
                ConditionExpr::Truthy {
                    field: "seo_og.image".into(),
                },
                ConditionExpr::Not(Box::new(ConditionExpr::Equals {
                    field: "root.featured".into(),
                    value: json!(false),
                })),
                ConditionExpr::In {
                    field: "seo_tags".into(),
                    values: vec![json!("rust")],
                },
            ],
        };
        assert_eq!(rewritten, expected);
    }

    #[test]
    fn yaml_deserializes_all_condition_variants() {
        let yaml = r#"
all:
  conditions:
    - equals:
        field: kind
        value: external
    - not_equals:
        field: status
        value: archived
    - truthy:
        field: share_image
    - in:
        field: channels
        values: ["web", "rss"]
    - any:
        conditions:
          - not:
              equals:
                field: root.featured
                value: false
"#;
        let parsed: ConditionExpr =
            serde_saphyr::from_str_with_options(yaml, crate::schema::blueprint::schema_yaml_options())
                .unwrap();
        let data = sample_data();
        // `share_image` is missing so truthy is false.
        assert!(!parsed.evaluate(&data));

        let mut populated = data;
        populated.insert("share_image".into(), FieldValue::String("og.png".into()));
        assert!(parsed.evaluate(&populated));
    }

    #[test]
    fn with_prefix_covers_not_equals_any_and_root_nested_paths() {
        let expr = ConditionExpr::Any {
            conditions: vec![
                ConditionExpr::NotEquals {
                    field: "status".into(),
                    value: json!("archived"),
                },
                ConditionExpr::Equals {
                    field: "root.nested.key".into(),
                    value: json!("keep"),
                },
                ConditionExpr::NotEquals {
                    field: "root.nested.other".into(),
                    value: json!("skip"),
                },
            ],
        };

        let rewritten = expr.with_prefix("card_");
        let expected = ConditionExpr::Any {
            conditions: vec![
                ConditionExpr::NotEquals {
                    field: "card_status".into(),
                    value: json!("archived"),
                },
                ConditionExpr::Equals {
                    field: "root.nested.key".into(),
                    value: json!("keep"),
                },
                ConditionExpr::NotEquals {
                    field: "root.nested.other".into(),
                    value: json!("skip"),
                },
            ],
        };
        assert_eq!(rewritten, expected);
    }

    #[test]
    fn evaluate_in_handles_empty_and_root_dot_paths_safely() {
        let data = sample_data();
        let ctx = ConditionContext {
            root: &data,
            local: &data,
        };

        // Empty path and bare "root." resolve safely to None -> Null / false without panicking.
        for bad_path in ["", "root.", "og.", ".leading", "og..image"] {
            assert!(
                !ConditionExpr::Truthy {
                    field: bad_path.into(),
                }
                .evaluate_in(&ctx)
            );
            assert!(
                ConditionExpr::Equals {
                    field: bad_path.into(),
                    value: json!(null),
                }
                .evaluate_in(&ctx)
            );
            assert!(
                ConditionExpr::NotEquals {
                    field: bad_path.into(),
                    value: json!("anything"),
                }
                .evaluate_in(&ctx)
            );
            assert!(
                ConditionExpr::In {
                    field: bad_path.into(),
                    values: vec![json!(null)],
                }
                .evaluate_in(&ctx)
            );
        }
    }
}
