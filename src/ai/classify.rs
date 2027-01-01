//! Calibrated classification services (`R8.1` Wave 3):
//!
//! - [`EditorialReadiness`]: `#[derive(laravel::ai::Classify)]` pre-publish readiness scorecard
//!   evaluated in a single decision-model forward pass.
//! - **Auto-Taxonomy Suggestions** ([`suggest_taxonomy_terms_for_entry`], [`pick_best_taxonomy_term`]):
//!   confidence-thresholded term selection grounded strictly in configured `Taxonomy` terms from
//!   `ContentGraph` (zero hallucinated slugs).
//! - **Multimodal Image-to-Alt Verification** ([`verify_asset_alt_text`]): verifies alt text
//!   against a stored raster image via `safe_asset_attachment` + `ai::classify(...).attach(...)`.

use std::collections::{BTreeMap, HashSet};

use laravel::ai::{
    self, AiSlice as _, BooleanQuestion, Classify as _, ScoreAnswer, Usage,
};
use laravel::config::ai::Ai;
use serde::{Deserialize, Serialize};
use serde_json::json;
use stoke_core::models::{Entry, Term};
use stoke_core::schema::FieldType;
use stoke_core::search::extract_searchable_entry_fields_in_graph;
use stoke_core::store::ContentGraph;
use stoke_media::normalize_asset_rel_path;

use crate::ai::media::RASTER_ATTACHMENT_MIMES;
use crate::ai::{
    AiServiceError, ensure_daily_budget_available, merge_usage, truncate_prompt_text,
};
use crate::compat::ai::{AiCapability, ensure_ai_capability, safe_asset_attachment};
use crate::state::AppState;

/// Default minimum calibrated probability required to emit an auto-taxonomy term suggestion.
pub const DEFAULT_TAXONOMY_THRESHOLD: f64 = 0.7;

/// Default minimum calibrated probability for image-to-alt verification to pass.
pub const DEFAULT_ALT_VERIFY_THRESHOLD: f64 = 0.7;

/// Maximum plain-text characters passed to classification models.
const MAX_CLASSIFY_TEXT_CHARS: usize = 10_000;

/// Maximum alt-text characters accepted for image-to-alt verification.
const MAX_VERIFY_ALT_CHARS: usize = 1_000;

/// Maximum candidate terms evaluated per taxonomy in one classification pass.
const MAX_TERMS_PER_TAXONOMY: usize = 32;

// ============================================================================
// 1. Calibrated Pre-Publish Editorial Readiness (`#[derive(ai::Classify)]`)
// ============================================================================

/// Calibrated pre-publish editorial readiness scorecard evaluated in one decision-model pass.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, laravel::ai::Classify)]
pub struct EditorialReadiness {
    /// Does this draft still contain unfinished placeholders such as TODO, TBD, Lorem ipsum, or bracketed editorial notes?
    #[classify(
        true_description = "Contains unfinished placeholders, TODO/TBD markers, lorem ipsum, or incomplete stubs.",
        false_description = "Complete editorial prose with no unfinished placeholders."
    )]
    pub has_placeholders: bool,

    /// Does the writing maintain a coherent, natural editorial tone appropriate for publication?
    #[classify(
        true_description = "Consistent, clear, human editorial tone fit for publication.",
        false_description = "Erratic, off-brand, robotic, or unpolished tone."
    )]
    pub matches_tone: bool,

    /// Rate the structural clarity, readability, and logical flow of this content.
    #[classify(levels = ["Unclear", "Adequate", "Clear", "Publication-ready"])]
    pub clarity: ScoreAnswer,

    /// Rate how well the headline, framing, and body support search discoverability and reader intent.
    #[classify(levels = ["Poor", "Fair", "Strong", "Optimized"])]
    pub seo_readiness: ScoreAnswer,
}

/// Result returned by [`evaluate_editorial_readiness`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditorialReadinessResult {
    /// Calibrated editorial readiness answers.
    pub readiness: EditorialReadiness,
    /// Provider name that fulfilled the classification.
    pub provider: String,
    /// Model ID that evaluated the scorecard.
    pub model: String,
    /// Token usage reported by the provider.
    pub usage: Usage,
}

/// Evaluates [`EditorialReadiness`] for `entry` in a single calibrated classification pass.
pub async fn evaluate_editorial_readiness(
    state: &AppState,
    entry: &Entry,
    ai_config: &Ai,
) -> Result<EditorialReadinessResult, AiServiceError> {
    let live_config = state.content_store.config();
    ensure_ai_capability(&live_config, ai_config, AiCapability::Classification)?;
    ensure_daily_budget_available(&live_config.ai).await?;

    let graph = state.content_store.load();
    let text = extract_classification_text(entry, &graph)?;
    let site_locale = live_config
        .site(&entry.site)
        .map(|s| s.locale.as_str())
        .unwrap_or("en");
    let collection_title = graph
        .collections
        .get(&entry.collection)
        .map(|c| c.title.as_str())
        .unwrap_or(entry.collection.as_str());

    let ctx = json!({
        "brand": live_config.brand.name,
        "collection": collection_title,
        "site": entry.site,
        "locale": site_locale,
    });

    let mut pending = EditorialReadiness::classify(text).context(&ctx);
    if let Some(provider) =
        crate::ai::resolve_capability_provider(ai_config, AiCapability::Classification)
    {
        pending = pending.provider(provider);
    }
    let response = pending.await.map_err(AiServiceError::provider)?;

    Ok(EditorialReadinessResult {
        readiness: response.output,
        provider: response.provider,
        model: response.model,
        usage: response.usage,
    })
}

// ============================================================================
// 2. Confidence-Thresholded Auto-Taxonomy Term Suggestions
// ============================================================================

/// One calibrated taxonomy term suggestion guaranteed to correspond to a real `Term` on disk.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SuggestedTaxonomyTerm {
    /// Existing taxonomy term slug (never fabricated).
    pub slug: String,
    /// Human-readable term title.
    pub title: String,
    /// Term unique identifier in `ContentGraph`.
    pub term_id: String,
    /// Calibrated probability (`0.0..=1.0`) exceeding the configured threshold.
    pub probability: f64,
    /// Calibrated confidence score (`0.0..=1.0`).
    pub confidence: f64,
}

/// Suggestions computed for a single configured taxonomy on a collection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaxonomyTermSuggestions {
    /// Taxonomy handle (e.g. `"categories"`, `"tags"`).
    pub taxonomy: String,
    /// Human-readable taxonomy title.
    pub taxonomy_title: String,
    /// Probability threshold applied to filter suggestions.
    pub threshold: f64,
    /// Total real terms configured for this taxonomy in the active site before candidate capping.
    pub total_terms: usize,
    /// `true` when `total_terms` exceeded the per-pass candidate cap and only the first batch was evaluated.
    pub truncated: bool,
    /// Suggested existing terms meeting `probability >= threshold`, sorted by probability descending.
    pub suggestions: Vec<SuggestedTaxonomyTerm>,
}

/// Options for [`suggest_taxonomy_terms_for_entry`] and [`classify_entry`].
#[derive(Debug, Clone, Copy)]
pub struct ClassifyEntryOptions {
    /// Evaluate [`EditorialReadiness`] scorecard (default `true`).
    pub include_readiness: bool,
    /// Evaluate configured collection taxonomies (default `true`).
    pub include_taxonomies: bool,
    /// Minimum calibrated probability required for taxonomy suggestions (`0.0..=1.0`, default `0.7`).
    pub threshold: f64,
    /// When `true`, evaluates every candidate term with independent boolean questions for
    /// multi-tag taxonomies; when `false`, picks the best-fitting term via `AiSlice::decide`.
    pub multi_tag: bool,
}

impl Default for ClassifyEntryOptions {
    fn default() -> Self {
        Self {
            include_readiness: true,
            include_taxonomies: true,
            threshold: DEFAULT_TAXONOMY_THRESHOLD,
            multi_tag: false,
        }
    }
}

/// Combined entry classification response returned by [`classify_entry`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntryClassificationReport {
    /// Evaluated entry ID.
    pub entry_id: String,
    /// Owning collection handle.
    pub collection: String,
    /// Entry site handle.
    pub site: String,
    /// Optional calibrated pre-publish readiness scorecard.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readiness: Option<EditorialReadiness>,
    /// Confidence-thresholded taxonomy term suggestions grounded strictly in real terms.
    pub taxonomies: Vec<TaxonomyTermSuggestions>,
    /// Provider name (from the last classification call, if any).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Model ID (from the last classification call, if any).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Aggregated token usage across classification calls.
    pub usage: Usage,
}

/// Selects the single best-fitting existing [`Term`] from `terms` using `laravel::ai`'s
/// `.decide(...).by(|t| &t.slug).describe(...).threshold(threshold)` API, returning `Ok(None)`
/// if fewer than 2 terms exist or if no term reaches `threshold`.
pub async fn pick_best_taxonomy_term<'a>(
    terms: &'a [Term],
    taxonomy_title: &str,
    content_text: &str,
    threshold: f64,
) -> Result<Option<&'a Term>, AiServiceError> {
    let validated = validate_threshold(threshold)?;
    if terms.len() < 2 {
        return Ok(None);
    }
    let question = format!(
        "Which '{taxonomy_title}' taxonomy term best fits this content?"
    );
    terms
        .decide(question, content_text)
        .by(|term| term.slug.clone())
        .describe(term_classifier_description)
        .threshold(validated)
        .await
        .map_err(AiServiceError::provider)
}

/// Suggests existing terms for every taxonomy configured on `entry`'s collection, strictly
/// grounded in `ContentGraph::terms_by_id` and filtered by `threshold` (`0.0..=1.0`).
pub async fn suggest_taxonomy_terms_for_entry(
    state: &AppState,
    entry: &Entry,
    threshold: f64,
    multi_tag: bool,
    ai_config: &Ai,
) -> Result<(Vec<TaxonomyTermSuggestions>, Option<String>, Option<String>, Usage), AiServiceError> {
    let live_config = state.content_store.config();
    ensure_ai_capability(&live_config, ai_config, AiCapability::Classification)?;
    ensure_daily_budget_available(&live_config.ai).await?;

    let clamped_threshold = validate_threshold(threshold)?;
    let cls_provider =
        crate::ai::resolve_capability_provider(ai_config, AiCapability::Classification);
    let graph = state.content_store.load();
    let text = extract_classification_text(entry, &graph)?;
    let configured_taxonomies = resolve_entry_taxonomy_handles(&graph, entry);

    let mut results = Vec::with_capacity(configured_taxonomies.len());
    let mut last_provider: Option<String> = None;
    let mut last_model: Option<String> = None;
    let mut total_usage = Usage::default();

    for tax_handle in configured_taxonomies {
        let Some(tax_cfg) = graph.taxonomies.get(&tax_handle) else {
            continue;
        };

        let (candidates, total_terms) = load_candidate_terms(&graph, &tax_handle, &entry.site);
        let truncated = total_terms > candidates.len();
        if candidates.is_empty() {
            results.push(TaxonomyTermSuggestions {
                taxonomy: tax_handle,
                taxonomy_title: tax_cfg.title.clone(),
                threshold: clamped_threshold,
                total_terms,
                truncated,
                suggestions: Vec::new(),
            });
            continue;
        }

        // Re-check daily token budget before each taxonomy call so an earlier taxonomy that
        // exhausts the workspace budget immediately halts subsequent provider calls.
        ensure_daily_budget_available(&live_config.ai).await?;

        let terms_by_slug: BTreeMap<&str, &Term> = candidates
            .iter()
            .map(|term| (term.slug.as_str(), term))
            .collect();

        let mut suggestions: Vec<SuggestedTaxonomyTerm> = Vec::new();

        if candidates.len() == 1 {
            let only = &candidates[0];
            let question = BooleanQuestion::new(format!(
                "Does the '{}' taxonomy term '{}' ({}) accurately apply to this content?",
                tax_cfg.title, only.title, only.slug
            ));
            let mut req = ai::classify(text.as_str()).decide(question);
            if let Some(ref provider) = cls_provider {
                req = req.provider(provider.clone());
            }
            let resp = req.await.map_err(AiServiceError::provider)?;

            merge_usage(&mut total_usage, &resp.usage);
            last_provider = Some(resp.provider);
            last_model = Some(resp.model);

            if resp.output.is_true_above(clamped_threshold) {
                suggestions.push(SuggestedTaxonomyTerm {
                    slug: only.slug.clone(),
                    title: only.title.clone(),
                    term_id: only.id.clone(),
                    probability: resp.output.probability,
                    confidence: resp.output.confidence,
                });
            }
        } else if multi_tag {
            let mut req = ai::classify(text.as_str());
            if let Some(ref provider) = cls_provider {
                req = req.provider(provider.clone());
            }
            for term in &candidates {
                let desc = term_classifier_description(term);
                req = req.boolean(
                    term.slug.clone(),
                    format!(
                        "Does the '{}' tag '{}' ({}) apply to this content?",
                        tax_cfg.title, term.title, desc
                    ),
                );
            }
            let resp = req
                .await
                .map_err(AiServiceError::provider)?;

            merge_usage(&mut total_usage, &resp.usage);
            last_provider = Some(resp.provider);
            last_model = Some(resp.model);

            for term in &candidates {
                if let Ok(ans) = resp.output.boolean(&term.slug)
                    && ans.is_true_above(clamped_threshold)
                {
                    suggestions.push(SuggestedTaxonomyTerm {
                        slug: term.slug.clone(),
                        title: term.title.clone(),
                        term_id: term.id.clone(),
                        probability: ans.probability,
                        confidence: ans.confidence,
                    });
                }
            }
        } else {
            let question = format!(
                "Which '{}' taxonomy term best fits this content?",
                tax_cfg.title
            );
            let mut req = candidates
                .decide(question, text.as_str())
                .by(|term| term.slug.clone())
                .describe(term_classifier_description);
            if let Some(ref provider) = cls_provider {
                req = req.provider(provider.clone());
            }
            let resp = req
                .answer()
                .await
                .map_err(AiServiceError::provider)?;

            merge_usage(&mut total_usage, &resp.usage);
            last_provider = Some(resp.provider);
            last_model = Some(resp.model);

            // Ground strictly against real `Term` slugs in `terms_by_slug` (never hallucinate).
            if resp.output.probability >= clamped_threshold
                && let Some(term) = terms_by_slug.get(resp.output.choice.as_str())
            {
                suggestions.push(SuggestedTaxonomyTerm {
                    slug: term.slug.clone(),
                    title: term.title.clone(),
                    term_id: term.id.clone(),
                    probability: resp.output.probability,
                    confidence: resp.output.confidence,
                });
            }
        }

        suggestions.sort_by(|a, b| {
            b.probability
                .total_cmp(&a.probability)
                .then_with(|| a.slug.cmp(&b.slug))
        });

        results.push(TaxonomyTermSuggestions {
            taxonomy: tax_handle,
            taxonomy_title: tax_cfg.title.clone(),
            threshold: clamped_threshold,
            total_terms,
            truncated,
            suggestions,
        });
    }

    Ok((results, last_provider, last_model, total_usage))
}

/// Runs calibrated editorial readiness and/or auto-taxonomy suggestions for `entry`.
pub async fn classify_entry(
    state: &AppState,
    entry: &Entry,
    options: ClassifyEntryOptions,
    ai_config: &Ai,
) -> Result<EntryClassificationReport, AiServiceError> {
    let live_config = state.content_store.config();
    ensure_ai_capability(&live_config, ai_config, AiCapability::Classification)?;
    let threshold = validate_threshold(options.threshold)?;

    let mut total_usage = Usage::default();
    let mut provider: Option<String> = None;
    let mut model: Option<String> = None;

    let readiness = if options.include_readiness {
        let res = evaluate_editorial_readiness(state, entry, ai_config).await?;
        merge_usage(&mut total_usage, &res.usage);
        provider = Some(res.provider);
        model = Some(res.model);
        Some(res.readiness)
    } else {
        None
    };

    let taxonomies = if options.include_taxonomies {
        let (tax_res, tax_provider, tax_model, tax_usage) = suggest_taxonomy_terms_for_entry(
            state,
            entry,
            threshold,
            options.multi_tag,
            ai_config,
        )
        .await?;
        merge_usage(&mut total_usage, &tax_usage);
        if tax_provider.is_some() {
            provider = tax_provider;
        }
        if tax_model.is_some() {
            model = tax_model;
        }
        tax_res
    } else {
        Vec::new()
    };

    Ok(EntryClassificationReport {
        entry_id: entry.id.clone(),
        collection: entry.collection.clone(),
        site: entry.site.clone(),
        readiness,
        taxonomies,
        provider,
        model,
        usage: total_usage,
    })
}

// ============================================================================
// 3. Multimodal Image-to-Alt QA Verification
// ============================================================================

/// Result returned by [`verify_asset_alt_text`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AltTextVerificationResult {
    /// Normalized disk-relative asset path.
    pub path: String,
    /// Alt text evaluated against the image.
    pub alt: String,
    /// `true` when `probability >= threshold`.
    pub accurate: bool,
    /// Calibrated probability (`0.0..=1.0`) that the alt text accurately describes the image.
    pub probability: f64,
    /// Calibrated confidence score (`0.0..=1.0`).
    pub confidence: f64,
    /// Threshold used to determine `accurate`.
    pub threshold: f64,
    /// Provider name that evaluated the image + alt text.
    pub provider: String,
    /// Model ID that evaluated the image + alt text.
    pub model: String,
    /// Token usage reported by the provider.
    pub usage: Usage,
}

/// Verifies whether `candidate_alt` (or the asset's stored `.meta/*.yaml` `alt` when `None`)
/// accurately and concisely describes the raster image at `rel_path`.
pub async fn verify_asset_alt_text(
    state: &AppState,
    rel_path: &str,
    candidate_alt: Option<&str>,
    threshold: Option<f64>,
    ai_config: &Ai,
) -> Result<AltTextVerificationResult, AiServiceError> {
    let live_config = state.content_store.config();
    ensure_ai_capability(&live_config, ai_config, AiCapability::Classification)?;
    ensure_daily_budget_available(&live_config.ai).await?;

    let effective_threshold =
        validate_threshold(threshold.unwrap_or(DEFAULT_ALT_VERIFY_THRESHOLD))?;
    let normalized = normalize_asset_rel_path(rel_path)?;

    let alt_text = match candidate_alt
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
    {
        Some(alt) => alt,
        None => state
            .media_service
            .get_meta(&normalized)
            .await?
            .and_then(|m| m.alt_text().map(str::to_owned))
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                AiServiceError::invalid_input(
                    Some("alt"),
                    format!("Asset '{normalized}' has no alt text to verify; supply 'alt' or generate alt text first."),
                )
            })?,
    };
    if alt_text.chars().count() > MAX_VERIFY_ALT_CHARS {
        return Err(AiServiceError::invalid_input(
            Some("alt"),
            format!("Alt text must be at most {MAX_VERIFY_ALT_CHARS} characters."),
        ));
    }

    let attachment = safe_asset_attachment(
        &state.media_service,
        &normalized,
        live_config.ai.media.max_attachment_bytes,
        RASTER_ATTACHMENT_MIMES,
    )
    .await?;

    let question = BooleanQuestion::new(
        "Does this alt text accurately and concisely describe the attached image?",
    )
    .true_description("Accurately and concisely describes the key visible subject of the image.")
    .false_description(
        "Inaccurate, unrelated, placeholder, overly generic, or misleading for the attached image.",
    );

    let mut req = ai::classify(alt_text.as_str())
        .attach(attachment)
        .decide(question);
    if let Some(provider) =
        crate::ai::resolve_capability_provider(ai_config, AiCapability::Classification)
    {
        req = req.provider(provider);
    }
    let response = req.await.map_err(AiServiceError::provider)?;

    let answer = response.output;
    Ok(AltTextVerificationResult {
        path: normalized,
        alt: alt_text,
        accurate: answer.is_true_above(effective_threshold),
        probability: answer.probability,
        confidence: answer.confidence,
        threshold: effective_threshold,
        provider: response.provider,
        model: response.model,
        usage: response.usage,
    })
}

// ============================================================================
// Helpers
// ============================================================================

fn validate_threshold(threshold: f64) -> Result<f64, AiServiceError> {
    if !threshold.is_finite() || !(0.0..=1.0).contains(&threshold) {
        return Err(AiServiceError::invalid_input(
            Some("threshold"),
            "Classification threshold must be a finite number between 0.0 and 1.0.",
        ));
    }
    Ok(threshold)
}

fn extract_classification_text(
    entry: &Entry,
    graph: &ContentGraph,
) -> Result<String, AiServiceError> {
    let (title, body) = extract_searchable_entry_fields_in_graph(entry, graph);
    let combined = match (title.trim(), body.trim()) {
        ("", "") => {
            return Err(AiServiceError::invalid_input(
                None,
                "Entry has no text content to classify.",
            ));
        }
        (t, "") => t.to_owned(),
        ("", b) => b.to_owned(),
        (t, b) => format!("{t}\n\n{b}"),
    };
    Ok(truncate_prompt_text(&combined, MAX_CLASSIFY_TEXT_CHARS))
}

/// Resolves the ordered list of configured taxonomy handles attached to `entry`'s collection
/// (and any `terms` Blueprint fields), restricted strictly to taxonomies present in `graph`.
fn resolve_entry_taxonomy_handles(graph: &ContentGraph, entry: &Entry) -> Vec<String> {
    let mut handles = Vec::new();
    let mut seen = HashSet::new();

    if let Some(col_cfg) = graph.collections.get(&entry.collection) {
        for tax in &col_cfg.taxonomies {
            if graph.taxonomies.contains_key(tax) && seen.insert(tax.clone()) {
                handles.push(tax.clone());
            }
        }
    }

    if let Some(bp) = graph.blueprint_for_entry(entry)
        && let Ok(resolved) = bp.resolve_fields(&graph.fieldsets, &graph.blocks)
    {
        for rf in resolved {
            if rf.field.field_type != FieldType::Terms {
                continue;
            }
            if let Some(single) = rf.field.config.get("taxonomy").and_then(|v| v.as_str())
                && graph.taxonomies.contains_key(single)
                && seen.insert(single.to_owned())
            {
                handles.push(single.to_owned());
            }
            if let Some(arr) = rf.field.config.get("taxonomies").and_then(|v| v.as_array()) {
                for item in arr.iter().filter_map(|v| v.as_str()) {
                    if graph.taxonomies.contains_key(item) && seen.insert(item.to_owned()) {
                        handles.push(item.to_owned());
                    }
                }
            }
        }
    }

    handles
}

/// Loads real [`Term`]s for `taxonomy` in `site` (falling back to the default site if no terms
/// exist specifically under `site`), sorted deterministically and capped at [`MAX_TERMS_PER_TAXONOMY`],
/// returning `(candidates, total_terms)`.
fn load_candidate_terms(graph: &ContentGraph, taxonomy: &str, site: &str) -> (Vec<Term>, usize) {
    let mut matching: Vec<Term> = graph
        .terms_by_id
        .values()
        .filter(|term| term.taxonomy == taxonomy && term.site == site)
        .map(|term| (**term).clone())
        .collect();

    if matching.is_empty()
        && let Some(default_site) = graph.config.default_site()
        && default_site.handle != site
    {
        matching = graph
            .terms_by_id
            .values()
            .filter(|term| term.taxonomy == taxonomy && term.site == default_site.handle)
            .map(|term| (**term).clone())
            .collect();
    }

    matching.sort_by(|a, b| a.slug.cmp(&b.slug).then_with(|| a.id.cmp(&b.id)));
    let total_terms = matching.len();
    matching.truncate(MAX_TERMS_PER_TAXONOMY);
    (matching, total_terms)
}

fn term_classifier_description(term: &Term) -> String {
    let extra = term
        .data
        .get("description")
        .or_else(|| term.data.get("summary"))
        .map(|val| val.as_plain_text())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    match extra {
        Some(desc) => format!("{}: {}", term.title, truncate_prompt_text(&desc, 160)),
        None => term.title.clone(),
    }
}
