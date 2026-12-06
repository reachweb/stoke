//! Uniform CMS element identity and entry lifecycle status types.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// Uniform element kind discriminator across entries, terms, assets, and globals.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ElementKind {
    /// A collection entry belonging to a specific collection handle.
    Entry {
        /// Collection handle (e.g., `"articles"`, `"pages"`).
        collection: String,
    },
    /// A taxonomy term belonging to a specific taxonomy handle.
    Term {
        /// Taxonomy handle (e.g., `"tags"`, `"categories"`).
        taxonomy: String,
    },
    /// A media asset stored on a configured filesystem disk.
    Asset {
        /// Disk handle (e.g., `"public"`, `"private"`).
        disk: String,
    },
    /// A global settings set.
    Global,
}

impl fmt::Display for ElementKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Entry { collection } => write!(f, "entry:{collection}"),
            Self::Term { taxonomy } => write!(f, "term:{taxonomy}"),
            Self::Asset { disk } => write!(f, "asset:{disk}"),
            Self::Global => f.write_str("global"),
        }
    }
}

/// Uniform element reference identifying any CMS element in a specific site.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ElementRef {
    /// Unique identifier (typically a ULID, UUIDv7, asset path, or global handle).
    pub id: String,
    /// Kind of element being referenced.
    pub kind: ElementKind,
    /// Site handle (e.g., `"default"`, `"en"`, `"fr"`).
    pub site: String,
}

impl ElementRef {
    /// Creates a reference to a collection entry.
    #[must_use]
    pub fn entry(
        id: impl Into<String>,
        collection: impl Into<String>,
        site: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            kind: ElementKind::Entry {
                collection: collection.into(),
            },
            site: site.into(),
        }
    }

    /// Creates a reference to a taxonomy term.
    #[must_use]
    pub fn term(
        id: impl Into<String>,
        taxonomy: impl Into<String>,
        site: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            kind: ElementKind::Term {
                taxonomy: taxonomy.into(),
            },
            site: site.into(),
        }
    }

    /// Creates a reference to a media asset on a disk.
    #[must_use]
    pub fn asset(
        id: impl Into<String>,
        disk: impl Into<String>,
        site: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            kind: ElementKind::Asset { disk: disk.into() },
            site: site.into(),
        }
    }

    /// Creates a reference to a global set.
    #[must_use]
    pub fn global(id: impl Into<String>, site: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            kind: ElementKind::Global,
            site: site.into(),
        }
    }
}

impl fmt::Display for ElementRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}:{}", self.kind, self.site, self.id)
    }
}

/// Publication lifecycle status of a content entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryStatus {
    /// Work-in-progress entry not visible on the public site.
    #[default]
    Draft,
    /// Entry awaiting editorial review before publication.
    InReview,
    /// Entry scheduled for automatic future publication.
    Scheduled,
    /// Live entry visible on the public site.
    Published,
    /// Retired entry no longer publicly served.
    Archived,
}

/// Error returned when parsing an unrecognized [`EntryStatus`] string.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "invalid entry status '{input}': expected one of 'draft', 'in_review', 'scheduled', 'published', 'archived'"
)]
pub struct ParseEntryStatusError {
    /// The unrecognized input string.
    pub input: String,
}

impl EntryStatus {
    /// Returns the canonical `snake_case` string representation of this status.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::InReview => "in_review",
            Self::Scheduled => "scheduled",
            Self::Published => "published",
            Self::Archived => "archived",
        }
    }

    /// Returns `true` if entries with this status are publicly visible.
    #[must_use]
    pub const fn is_public(&self) -> bool {
        matches!(self, Self::Published)
    }
}

impl fmt::Display for EntryStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for EntryStatus {
    type Err = ParseEntryStatusError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "draft" => Ok(Self::Draft),
            "in_review" => Ok(Self::InReview),
            "scheduled" => Ok(Self::Scheduled),
            "published" => Ok(Self::Published),
            "archived" => Ok(Self::Archived),
            _ => Err(ParseEntryStatusError {
                input: s.to_owned(),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};

    use serde_json::json;

    use super::*;

    #[test]
    fn element_kind_serde_snake_case_round_trips() {
        let cases = [
            (
                ElementKind::Entry {
                    collection: "articles".into(),
                },
                json!({ "entry": { "collection": "articles" } }),
            ),
            (
                ElementKind::Term {
                    taxonomy: "tags".into(),
                },
                json!({ "term": { "taxonomy": "tags" } }),
            ),
            (
                ElementKind::Asset {
                    disk: "public".into(),
                },
                json!({ "asset": { "disk": "public" } }),
            ),
            (ElementKind::Global, json!("global")),
        ];

        for (kind, expected_json) in cases {
            let serialized = serde_json::to_value(&kind).unwrap();
            assert_eq!(serialized, expected_json);
            let deserialized: ElementKind = serde_json::from_value(serialized).unwrap();
            assert_eq!(deserialized, kind);
        }
    }

    #[test]
    fn element_ref_constructors_display_equality_and_hashing() {
        let entry_ref = ElementRef::entry("01J00000000000000000000001", "articles", "en");
        let term_ref = ElementRef::term("rust", "tags", "en");
        let asset_ref = ElementRef::asset("heroes/cover.jpg", "public", "default");
        let global_ref = ElementRef::global("site_settings", "en");

        assert_eq!(
            entry_ref.to_string(),
            "entry:articles:en:01J00000000000000000000001"
        );
        assert_eq!(term_ref.to_string(), "term:tags:en:rust");
        assert_eq!(
            asset_ref.to_string(),
            "asset:public:default:heroes/cover.jpg"
        );
        assert_eq!(global_ref.to_string(), "global:en:site_settings");

        // Round-trip through serde_json.
        let json_val = serde_json::to_value(&entry_ref).unwrap();
        let parsed: ElementRef = serde_json::from_value(json_val).unwrap();
        assert_eq!(parsed, entry_ref);

        // Equality and Hash behavior in HashSet and HashMap.
        let duplicate = ElementRef::entry("01J00000000000000000000001", "articles", "en");
        let different_site = ElementRef::entry("01J00000000000000000000001", "articles", "fr");

        let mut set = HashSet::new();
        assert!(set.insert(entry_ref.clone()));
        assert!(!set.insert(duplicate));
        assert!(set.insert(different_site.clone()));
        assert!(set.insert(term_ref.clone()));
        assert!(set.insert(asset_ref.clone()));
        assert!(set.insert(global_ref.clone()));
        assert_eq!(set.len(), 5);

        let mut map = HashMap::new();
        map.insert(entry_ref.clone(), "en-article");
        map.insert(different_site.clone(), "fr-article");
        assert_eq!(map.get(&entry_ref), Some(&"en-article"));
        assert_eq!(map.get(&different_site), Some(&"fr-article"));
    }

    #[test]
    fn entry_status_serde_display_from_str_and_visibility() {
        assert_eq!(EntryStatus::default(), EntryStatus::Draft);

        let all = [
            (EntryStatus::Draft, "draft", false),
            (EntryStatus::InReview, "in_review", false),
            (EntryStatus::Scheduled, "scheduled", false),
            (EntryStatus::Published, "published", true),
            (EntryStatus::Archived, "archived", false),
        ];

        for (status, expected_str, expected_public) in all {
            assert_eq!(status.as_str(), expected_str);
            assert_eq!(status.to_string(), expected_str);
            assert_eq!(status.is_public(), expected_public);
            assert_eq!(EntryStatus::from_str(expected_str), Ok(status));

            let serialized = serde_json::to_value(status).unwrap();
            assert_eq!(serialized, json!(expected_str));
            let deserialized: EntryStatus = serde_json::from_value(serialized).unwrap();
            assert_eq!(deserialized, status);
        }

        // Reject uppercase, hyphenated, and unknown status values.
        for invalid in ["Draft", "in-review", "PUBLISHED", "deleted", ""] {
            let err = EntryStatus::from_str(invalid).unwrap_err();
            assert_eq!(err.input, invalid);
            assert!(err.to_string().contains(invalid));
            assert!(serde_json::from_value::<EntryStatus>(json!(invalid)).is_err());
        }
    }
}
