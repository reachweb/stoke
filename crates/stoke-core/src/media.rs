//! Canonical media extension-to-MIME inference shared across Stoke crates.
//!
//! Used as a consistent fallback whenever an asset lacks a `.meta/<file>.yaml` sidecar
//! (e.g., manually copied audio/video/image assets validated against `allowed_mime_types`
//! or served directly via `/assets/*`).

use std::path::Path;

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

/// Single-language or per-site localized text (used for asset `alt` metadata in `.meta/*.yaml`).
///
/// Serializes and deserializes transparently as either a plain YAML string
/// (`alt: Sunrise over the harbor`) or a per-site mapping (`alt: { el: "...", en: "..." }`),
/// preserving zero-byte Git diffs for existing single-language sidecars while enabling
/// multi-site alt text in bilingual and multilingual projects.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum LocalizedText {
    /// Single-language string value.
    Single(String),
    /// Site-handle-keyed localized strings (`{ el: "...", en: "..." }`).
    Localized(IndexMap<String, String>),
}

impl LocalizedText {
    /// Returns `true` when there is no non-empty text for any language.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        match self {
            Self::Single(s) => s.trim().is_empty(),
            Self::Localized(map) => map.values().all(|v| v.trim().is_empty()),
        }
    }

    /// Resolves text along an ordered `site_chain` (e.g., `["en", "el"]`), falling back to the
    /// first non-empty entry in a localized map when none of `site_chain` has a value.
    #[must_use]
    pub fn resolve<'a>(&'a self, site_chain: &[&str]) -> Option<&'a str> {
        match self {
            Self::Single(s) => (!s.trim().is_empty()).then_some(s.as_str()),
            Self::Localized(map) => {
                for site in site_chain {
                    if let Some(val) = map.get(*site)
                        && !val.trim().is_empty()
                    {
                        return Some(val.as_str());
                    }
                }
                map.values()
                    .find(|v| !v.trim().is_empty())
                    .map(String::as_str)
            }
        }
    }

    /// Resolves text strictly for `site`: returns the plain string for [`Self::Single`], or only
    /// `map.get(site)` for [`Self::Localized`] (never falling back to another language).
    #[must_use]
    pub fn resolve_exact(&self, site: &str) -> Option<&str> {
        match self {
            Self::Single(s) => (!s.trim().is_empty()).then_some(s.as_str()),
            Self::Localized(map) => map
                .get(site)
                .filter(|v| !v.trim().is_empty())
                .map(String::as_str),
        }
    }

    /// Returns the single string, or the first non-empty localized value when no site context is
    /// available.
    #[must_use]
    pub fn default_text(&self) -> Option<&str> {
        self.resolve(&[])
    }

    /// Returns the underlying string if this is [`Self::Single`].
    #[must_use]
    pub fn as_single(&self) -> Option<&str> {
        match self {
            Self::Single(s) => Some(s.as_str()),
            Self::Localized(_) => None,
        }
    }

    /// Returns the per-site map if this is [`Self::Localized`].
    #[must_use]
    pub fn as_map(&self) -> Option<&IndexMap<String, String>> {
        match self {
            Self::Single(_) => None,
            Self::Localized(map) => Some(map),
        }
    }

    /// Returns `true` if any value (single or localized) matches `needle` case-insensitively
    /// (supporting Unicode case folding for non-ASCII locales such as Greek/Cyrillic).
    #[must_use]
    pub fn contains_ascii_case_insensitive(&self, needle_lower: &str) -> bool {
        let needle = needle_lower.to_lowercase();
        match self {
            Self::Single(s) => s.to_lowercase().contains(&needle),
            Self::Localized(map) => map.values().any(|v| v.to_lowercase().contains(&needle)),
        }
    }

    /// Returns an iterator over all non-empty string values across single or localized forms.
    pub fn all_values(&self) -> Vec<&str> {
        match self {
            Self::Single(s) => {
                if s.trim().is_empty() {
                    Vec::new()
                } else {
                    vec![s.as_str()]
                }
            }
            Self::Localized(map) => map
                .values()
                .filter(|v| !v.trim().is_empty())
                .map(String::as_str)
                .collect(),
        }
    }

    /// Updates or removes a single `site` entry in place.
    ///
    /// - If `current` is `Some(Single(_))` and `site` matches `default_site` (or `"default"`),
    ///   keeps the [`Self::Single`] representation so single-language sidecars stay zero-byte diff.
    /// - If `current` is `Some(Single(prev))` and `site` differs from `default_site`, promotes
    ///   `prev` into a [`Self::Localized`] map under `default_site` (or `"default"`) so the
    ///   existing language's text is never lost.
    /// - Ignores empty/whitespace `site` keys and returns `None` when the resulting value is empty.
    pub fn apply_site_update(
        current: Option<Self>,
        site: &str,
        value: Option<String>,
        default_site: Option<&str>,
    ) -> Option<Self> {
        let trimmed_site = site.trim();
        if trimmed_site.is_empty() {
            return current;
        }
        let cleaned = value.and_then(|v| {
            let trimmed = v.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        });
        let existing_key = default_site
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("default");

        let mut map = match current {
            None => IndexMap::new(),
            Some(Self::Localized(m)) => m,
            Some(Self::Single(prev)) => {
                if trimmed_site == existing_key {
                    return cleaned.map(Self::Single);
                }
                let mut m = IndexMap::new();
                let trimmed_prev = prev.trim();
                if !trimmed_prev.is_empty() {
                    m.insert(existing_key.to_owned(), trimmed_prev.to_owned());
                }
                m
            }
        };

        match cleaned {
            Some(text) => {
                map.insert(trimmed_site.to_owned(), text);
            }
            None => {
                map.shift_remove(trimmed_site);
            }
        }

        if map.is_empty() {
            None
        } else {
            Some(Self::Localized(map))
        }
    }

    /// Updates plain `alt` text without clobbering sibling languages:
    /// - When `current` is already [`Self::Localized`], updates only `default_site` (or `"default"`)
    ///   and preserves all other site entries.
    /// - Otherwise sets or clears [`Self::Single`], preserving zero-byte Git diffs on single-site
    ///   sidecars.
    pub fn apply_preserving_localized(
        current: Option<Self>,
        value: Option<String>,
        default_site: Option<&str>,
    ) -> Option<Self> {
        let cleaned = value.and_then(|v| {
            let trimmed = v.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        });
        match current {
            Some(Self::Localized(map)) => {
                let target_site = default_site
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("default");
                Self::apply_site_update(Some(Self::Localized(map)), target_site, cleaned, default_site)
            }
            None | Some(Self::Single(_)) => cleaned.map(Self::Single),
        }
    }
}

impl From<String> for LocalizedText {
    fn from(value: String) -> Self {
        Self::Single(value)
    }
}

impl From<&str> for LocalizedText {
    fn from(value: &str) -> Self {
        Self::Single(value.to_owned())
    }
}

impl From<IndexMap<String, String>> for LocalizedText {
    fn from(map: IndexMap<String, String>) -> Self {
        Self::Localized(map)
    }
}

impl PartialEq<str> for LocalizedText {
    fn eq(&self, other: &str) -> bool {
        matches!(self, Self::Single(s) if s == other)
    }
}

impl PartialEq<&str> for LocalizedText {
    fn eq(&self, other: &&str) -> bool {
        matches!(self, Self::Single(s) if s == *other)
    }
}

impl PartialEq<String> for LocalizedText {
    fn eq(&self, other: &String) -> bool {
        matches!(self, Self::Single(s) if s == other)
    }
}

/// Infers a canonical MIME type from a file extension (case-insensitive, with or without leading `.`).
#[must_use]
pub fn infer_mime_from_ext(ext: &str) -> Option<&'static str> {
    let clean = ext.trim().trim_start_matches('.').to_ascii_lowercase();
    match clean.as_str() {
        // Images
        "jpg" | "jpeg" => Some("image/jpeg"),
        "png" => Some("image/png"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "avif" => Some("image/avif"),
        "svg" => Some("image/svg+xml"),
        "ico" => Some("image/x-icon"),
        "bmp" => Some("image/bmp"),
        "tif" | "tiff" => Some("image/tiff"),
        "heic" => Some("image/heic"),
        "heif" => Some("image/heif"),
        // Audio
        "mp3" => Some("audio/mpeg"),
        "m4a" | "m4b" => Some("audio/mp4"),
        "aac" => Some("audio/aac"),
        "wav" => Some("audio/wav"),
        "ogg" | "oga" | "opus" => Some("audio/ogg"),
        "flac" => Some("audio/flac"),
        "weba" => Some("audio/webm"),
        // Video
        "mp4" | "m4v" => Some("video/mp4"),
        "webm" => Some("video/webm"),
        "mov" => Some("video/quicktime"),
        "ogv" => Some("video/ogg"),
        // Documents, web assets, fonts & archives
        "pdf" => Some("application/pdf"),
        "json" => Some("application/json"),
        "txt" => Some("text/plain"),
        "md" | "markdown" => Some("text/markdown"),
        "html" | "htm" => Some("text/html"),
        "css" => Some("text/css"),
        "js" | "mjs" => Some("text/javascript"),
        "xml" => Some("application/xml"),
        "zip" => Some("application/zip"),
        "csv" => Some("text/csv"),
        "vtt" => Some("text/vtt"),
        "woff" => Some("font/woff"),
        "woff2" => Some("font/woff2"),
        "ttf" => Some("font/ttf"),
        "otf" => Some("font/otf"),
        _ => None,
    }
}

/// Infers a canonical MIME type from a filesystem path's extension.
#[must_use]
pub fn infer_mime_from_extension(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?;
    infer_mime_from_ext(ext)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn infers_common_audio_and_video_extensions() {
        assert_eq!(infer_mime_from_extension(Path::new("audio/clip.m4a")), Some("audio/mp4"));
        assert_eq!(infer_mime_from_extension(Path::new("audio/book.M4B")), Some("audio/mp4"));
        assert_eq!(infer_mime_from_extension(Path::new("audio/song.mp3")), Some("audio/mpeg"));
        assert_eq!(infer_mime_from_extension(Path::new("audio/tone.wav")), Some("audio/wav"));
        assert_eq!(infer_mime_from_extension(Path::new("audio/voice.ogg")), Some("audio/ogg"));
        assert_eq!(infer_mime_from_extension(Path::new("audio/voice.oga")), Some("audio/ogg"));
        assert_eq!(infer_mime_from_extension(Path::new("audio/voice.opus")), Some("audio/ogg"));
        assert_eq!(infer_mime_from_extension(Path::new("audio/master.flac")), Some("audio/flac"));
        assert_eq!(infer_mime_from_extension(Path::new("audio/web.weba")), Some("audio/webm"));
        assert_eq!(infer_mime_from_extension(Path::new("audio/raw.aac")), Some("audio/aac"));
        assert_eq!(infer_mime_from_extension(Path::new("video/hero.mp4")), Some("video/mp4"));
        assert_eq!(infer_mime_from_extension(Path::new("video/hero.m4v")), Some("video/mp4"));
        assert_eq!(infer_mime_from_extension(Path::new("video/clip.mov")), Some("video/quicktime"));
        assert_eq!(infer_mime_from_extension(Path::new("video/clip.webm")), Some("video/webm"));
        assert_eq!(infer_mime_from_extension(Path::new("unknown.bin")), None);
    }

    #[test]
    fn localized_text_roundtrips_plain_string_and_map_in_yaml() {
        #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
        struct Wrapper {
            #[serde(default, skip_serializing_if = "Option::is_none")]
            alt: Option<LocalizedText>,
        }

        // Plain string preserves exact single-string representation
        let single: Wrapper = serde_saphyr::from_str("alt: Sunrise over harbor\n").unwrap();
        assert_eq!(
            single.alt,
            Some(LocalizedText::Single("Sunrise over harbor".to_owned()))
        );
        let single_yaml = serde_saphyr::to_string(&single).unwrap();
        assert!(single_yaml.contains("alt: Sunrise over harbor"));

        // Localized map preserves key order and resolves along fallback chain
        let multi: Wrapper =
            serde_saphyr::from_str("alt:\n  el: Ανατολή στο λιμάνι\n  en: Sunrise over harbor\n")
                .unwrap();
        let alt = multi.alt.as_ref().unwrap();
        assert_eq!(alt.resolve(&["en", "el"]), Some("Sunrise over harbor"));
        assert_eq!(alt.resolve(&["el"]), Some("Ανατολή στο λιμάνι"));
        assert_eq!(alt.resolve(&["fr", "el"]), Some("Ανατολή στο λιμάνι"));
        assert_eq!(alt.resolve_exact("fr"), None);

        let multi_yaml = serde_saphyr::to_string(&multi).unwrap();
        let reparsed: Wrapper = serde_saphyr::from_str(&multi_yaml).unwrap();
        assert_eq!(reparsed, multi);

        // Promoting single -> localized preserves existing default site text
        let promoted = LocalizedText::apply_site_update(
            single.alt.clone(),
            "en",
            Some("English sunrise".to_owned()),
            Some("el"),
        )
        .unwrap();
        assert_eq!(promoted.resolve_exact("el"), Some("Sunrise over harbor"));
        assert_eq!(promoted.resolve_exact("en"), Some("English sunrise"));

        // Updating default site on Single keeps Single representation (zero-byte Git diff)
        let kept_single = LocalizedText::apply_site_update(
            single.alt.clone(),
            "el",
            Some("Sunrise over harbor".to_owned()),
            Some("el"),
        );
        assert_eq!(kept_single, single.alt);

        // `apply_preserving_localized` updates only default site when localized, preserving siblings
        let preserved = LocalizedText::apply_preserving_localized(
            Some(promoted),
            Some("Updated Greek".to_owned()),
            Some("el"),
        )
        .unwrap();
        assert_eq!(preserved.resolve_exact("el"), Some("Updated Greek"));
        assert_eq!(preserved.resolve_exact("en"), Some("English sunrise"));

        // Unicode case-insensitive search matches Greek uppercase/lowercase
        assert!(multi.alt.as_ref().unwrap().contains_ascii_case_insensitive("ανατολή"));
    }
}
