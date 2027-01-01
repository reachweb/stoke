//! Type-safe content [`EntryQuery`] builder with filtering, taxonomy intersection,
//! deterministic sorting, pagination, scheduled/future hiding, and multi-site fallback.

use std::cmp::Ordering;
use std::collections::HashSet;
use std::sync::Arc;

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::models::{Entry, SortDirection};
use crate::schema::{EntryStatus, FieldType, FieldValue};
use crate::store::{ContentGraph, MAX_LINEAGE_HOPS};

/// Paginated query result envelope returned by [`EntryQuery::paginate`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaginatedResult<T> {
    /// Items belonging to the requested page.
    pub items: Vec<T>,
    /// Total number of matching items across all pages.
    pub total: usize,
    /// 1-based current page number (clamped to `>= 1`).
    pub page: usize,
    /// Maximum items per page (clamped to `>= 1`).
    pub per_page: usize,
    /// Total number of pages (`0` when `total == 0`).
    pub total_pages: usize,
    /// Whether a previous page exists (`page > 1 && total > 0`).
    pub has_prev: bool,
    /// Whether a subsequent page exists (`page < total_pages`).
    pub has_next: bool,
}

/// Filter operator applied by [`EntryQuery`] predicates.
#[derive(Debug, Clone, PartialEq)]
pub enum FilterOp {
    /// Exact equality (`==`).
    Eq(FieldValue),
    /// Inequality (`!=`).
    Neq(FieldValue),
    /// Case-insensitive substring match on strings/rich text, or membership check on lists.
    Contains(FieldValue),
    /// Matches if the field value (or any element of a list field) equals any value in the list.
    In(Vec<FieldValue>),
    /// Strictly greater than (`>`).
    Gt(FieldValue),
    /// Greater than or equal (`>=`).
    Gte(FieldValue),
    /// Strictly less than (`<`).
    Lt(FieldValue),
    /// Less than or equal (`<=`).
    Lte(FieldValue),
}

#[derive(Debug, Clone)]
struct FieldFilter {
    field: String,
    op: FilterOp,
}

#[derive(Debug, Clone)]
struct TaxonomyFilter {
    taxonomy: String,
    term_slug: String,
}

/// Fluent, lock-free query builder operating over an immutable [`ContentGraph`] snapshot.
///
/// By default, `EntryQuery` behaves as a public query:
/// - Only entries with [`EntryStatus::Published`] are returned.
/// - Published entries with `published_at > now` (future-dated posts) are hidden.
///
/// Call [`.status(...)`](Self::status), [`.statuses(...)`](Self::statuses),
/// [`.include_drafts()`](Self::include_drafts), [`.include_future()`](Self::include_future),
/// or [`.as_of(...)`](Self::as_of) to customize visibility rules.
#[derive(Debug, Clone)]
pub struct EntryQuery<'a> {
    graph: &'a ContentGraph,
    collections: Option<Vec<String>>,
    site: Option<String>,
    site_fallback: bool,
    statuses: Option<Vec<EntryStatus>>,
    include_all_statuses: bool,
    include_future: bool,
    as_of: Option<DateTime<Utc>>,
    filters: Vec<FieldFilter>,
    taxonomy_filters: Vec<TaxonomyFilter>,
    sort: Option<(String, SortDirection)>,
    limit: Option<usize>,
    offset: Option<usize>,
}

impl<'a> EntryQuery<'a> {
    /// Creates a new public [`EntryQuery`] over `graph`.
    #[must_use]
    pub fn new(graph: &'a ContentGraph) -> Self {
        Self {
            graph,
            collections: None,
            site: None,
            site_fallback: false,
            statuses: None,
            include_all_statuses: false,
            include_future: false,
            as_of: None,
            filters: Vec::new(),
            taxonomy_filters: Vec::new(),
            sort: None,
            limit: None,
            offset: None,
        }
    }

    /// Restricts results to a single collection handle.
    #[must_use]
    pub fn collection(mut self, handle: impl Into<String>) -> Self {
        self.collections = Some(vec![handle.into()]);
        self
    }

    /// Restricts results to entries belonging to any of the provided collection handles.
    #[must_use]
    pub fn collections<I, S>(mut self, handles: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.collections = Some(handles.into_iter().map(Into::into).collect());
        self
    }

    /// Scopes results to a specific site handle (e.g. `"en"`, `"fr"`).
    #[must_use]
    pub fn site(mut self, site: impl Into<String>) -> Self {
        self.site = Some(site.into());
        self
    }

    /// Enables or disables multi-site fallback walking [`ContentGraph::resolve_site_fallback_chain`].
    ///
    /// When enabled alongside [`.site(...)`](Self::site), entries from fallback sites are included
    /// unless a higher-precedence site in the chain already provides an entry in the same
    /// `origin_id` lineage (preventing duplicates).
    #[must_use]
    pub const fn with_site_fallback(mut self, enabled: bool) -> Self {
        self.site_fallback = enabled;
        self
    }

    /// Convenience alias for [`.with_site_fallback(true)`](Self::with_site_fallback).
    #[must_use]
    pub const fn fallback_to_origin(mut self) -> Self {
        self.site_fallback = true;
        self
    }

    /// Filters results to entries matching a single [`EntryStatus`].
    #[must_use]
    pub fn status(mut self, status: EntryStatus) -> Self {
        self.include_all_statuses = false;
        self.statuses = Some(vec![status]);
        self
    }

    /// Filters results to entries matching any status in `statuses`.
    #[must_use]
    pub fn statuses<I>(mut self, statuses: I) -> Self
    where
        I: IntoIterator<Item = EntryStatus>,
    {
        self.include_all_statuses = false;
        self.statuses = Some(statuses.into_iter().collect());
        self
    }

    /// Includes entries of all statuses (draft, in-review, scheduled, published, archived).
    #[must_use]
    pub fn include_drafts(mut self) -> Self {
        self.include_all_statuses = true;
        self.statuses = None;
        self
    }

    /// Includes future-dated published entries (`published_at > now`).
    #[must_use]
    pub const fn include_future(mut self) -> Self {
        self.include_future = true;
        self
    }

    /// Sets the reference timestamp used for future-dated publication checks (defaults to `Utc::now()`).
    #[must_use]
    pub const fn as_of(mut self, now: DateTime<Utc>) -> Self {
        self.as_of = Some(now);
        self
    }

    /// Filters entries where `field == val`.
    #[must_use]
    pub fn where_eq(mut self, field: impl Into<String>, val: FieldValue) -> Self {
        self.filters.push(FieldFilter {
            field: field.into(),
            op: FilterOp::Eq(val),
        });
        self
    }

    /// Filters entries where `field != val`.
    #[must_use]
    pub fn where_neq(mut self, field: impl Into<String>, val: FieldValue) -> Self {
        self.filters.push(FieldFilter {
            field: field.into(),
            op: FilterOp::Neq(val),
        });
        self
    }

    /// Filters entries where string/rich-text `field` contains `val` (case-insensitive)
    /// or list `field` contains an element equal to `val`.
    #[must_use]
    pub fn where_contains(mut self, field: impl Into<String>, val: FieldValue) -> Self {
        self.filters.push(FieldFilter {
            field: field.into(),
            op: FilterOp::Contains(val),
        });
        self
    }

    /// Filters entries where `field` (or any item in list `field`) matches any value in `vals`.
    #[must_use]
    pub fn where_in(mut self, field: impl Into<String>, vals: Vec<FieldValue>) -> Self {
        self.filters.push(FieldFilter {
            field: field.into(),
            op: FilterOp::In(vals),
        });
        self
    }

    /// Filters entries where `field > val`.
    #[must_use]
    pub fn where_gt(mut self, field: impl Into<String>, val: FieldValue) -> Self {
        self.filters.push(FieldFilter {
            field: field.into(),
            op: FilterOp::Gt(val),
        });
        self
    }

    /// Filters entries where `field >= val`.
    #[must_use]
    pub fn where_gte(mut self, field: impl Into<String>, val: FieldValue) -> Self {
        self.filters.push(FieldFilter {
            field: field.into(),
            op: FilterOp::Gte(val),
        });
        self
    }

    /// Filters entries where `field < val`.
    #[must_use]
    pub fn where_lt(mut self, field: impl Into<String>, val: FieldValue) -> Self {
        self.filters.push(FieldFilter {
            field: field.into(),
            op: FilterOp::Lt(val),
        });
        self
    }

    /// Filters entries where `field <= val`.
    #[must_use]
    pub fn where_lte(mut self, field: impl Into<String>, val: FieldValue) -> Self {
        self.filters.push(FieldFilter {
            field: field.into(),
            op: FilterOp::Lte(val),
        });
        self
    }

    /// Filters entries associated with `term_slug` (or term ID) in `taxonomy`.
    ///
    /// Chained `.where_taxonomy(...)` calls perform a logical **AND** intersection.
    #[must_use]
    pub fn where_taxonomy(
        mut self,
        taxonomy: impl Into<String>,
        term_slug: impl Into<String>,
    ) -> Self {
        self.taxonomy_filters.push(TaxonomyFilter {
            taxonomy: taxonomy.into(),
            term_slug: term_slug.into(),
        });
        self
    }

    /// Sorts results by `field` (system or Blueprint data field) in direction `dir`,
    /// with a deterministic tie-breaker on `entry.id`.
    #[must_use]
    pub fn sort_by(mut self, field: impl Into<String>, dir: SortDirection) -> Self {
        self.sort = Some((field.into(), dir));
        self
    }

    /// Caps the maximum number of entries returned by [`.get()`](Self::get).
    #[must_use]
    pub const fn limit(mut self, n: usize) -> Self {
        self.limit = Some(n);
        self
    }

    /// Skips the first `n` matching entries in [`.get()`](Self::get) and [`.first()`](Self::first).
    #[must_use]
    pub const fn offset(mut self, n: usize) -> Self {
        self.offset = Some(n);
        self
    }

    /// Executes the query, returning matching entries sorted and sliced by `offset` and `limit`.
    #[must_use]
    pub fn get(&self) -> Vec<Arc<Entry>> {
        let offset = self.offset.unwrap_or(0);
        let top_k = self.limit.map(|l| offset.saturating_add(l));
        let mut entries = self.collect_and_sort_top_k(top_k);
        if offset >= entries.len() {
            return Vec::new();
        }
        if offset > 0 {
            entries = entries.split_off(offset);
        }
        if let Some(limit) = self.limit {
            entries.truncate(limit);
        }
        entries
    }

    /// Executes the query and returns the first matching entry (respecting `offset`).
    #[must_use]
    pub fn first(&self) -> Option<Arc<Entry>> {
        let start = self.offset.unwrap_or(0);
        let mut entries = self.collect_and_sort_top_k(Some(start.saturating_add(1)));
        if start >= entries.len() {
            return None;
        }
        Some(entries.swap_remove(start))
    }

    /// Returns the total count of entries matching all filters (ignoring `limit` and `offset`).
    #[must_use]
    pub fn count(&self) -> usize {
        if self.site.is_some() && self.site_fallback {
            return self.collect_matching_unsorted().len();
        }
        let now = self.as_of.unwrap_or_else(Utc::now);
        let site_filter = self.site.as_deref();
        match &self.collections {
            Some(cols) if cols.len() == 1 => {
                let Some(ids) = self.graph.entries_by_collection.get(&cols[0]) else {
                    return 0;
                };
                ids.iter()
                    .filter_map(|id| self.graph.entries_by_id.get(id))
                    .filter(|e| {
                        site_filter.is_none_or(|s| e.site == s)
                            && self.matches_visibility(e, now)
                            && self.matches_field_filters(e)
                            && self.matches_taxonomy_filters(e)
                    })
                    .count()
            }
            Some(cols) => {
                let mut seen_ids: HashSet<&str> = HashSet::new();
                let mut total = 0usize;
                for col in cols {
                    if let Some(ids) = self.graph.entries_by_collection.get(col) {
                        for id in ids {
                            if seen_ids.insert(id.as_str())
                                && let Some(e) = self.graph.entries_by_id.get(id)
                                && site_filter.is_none_or(|s| e.site == s)
                                && self.matches_visibility(e, now)
                                && self.matches_field_filters(e)
                                && self.matches_taxonomy_filters(e)
                            {
                                total += 1;
                            }
                        }
                    }
                }
                total
            }
            None => self
                .graph
                .entries_by_id
                .values()
                .filter(|e| {
                    site_filter.is_none_or(|s| e.site == s)
                        && self.matches_visibility(e, now)
                        && self.matches_field_filters(e)
                        && self.matches_taxonomy_filters(e)
                })
                .count(),
        }
    }

    /// Executes the query and returns a 1-based [`PaginatedResult`].
    ///
    /// Both `page` and `per_page` are safely clamped to `>= 1`.
    #[must_use]
    pub fn paginate(&self, page: usize, per_page: usize) -> PaginatedResult<Arc<Entry>> {
        let page = page.max(1);
        let per_page = per_page.max(1);
        let start = page.saturating_sub(1).saturating_mul(per_page);
        let needed = start.saturating_add(per_page);

        let entries = self.collect_matching_unsorted();
        let total = entries.len();
        let total_pages = if total == 0 {
            0
        } else {
            total.div_ceil(per_page)
        };

        let items = if start >= total {
            Vec::new()
        } else {
            let mut sorted = self.sort_entries_top_k(entries, Some(needed));
            let mut sliced = if start > 0 {
                sorted.split_off(start)
            } else {
                sorted
            };
            sliced.truncate(per_page);
            sliced
        };

        PaginatedResult {
            items,
            total,
            page,
            per_page,
            total_pages,
            has_prev: page > 1 && total > 0,
            has_next: page < total_pages,
        }
    }

    // =========================================================================
    // Internal Execution Pipeline
    // =========================================================================

    fn collect_and_sort_top_k(&self, top_k: Option<usize>) -> Vec<Arc<Entry>> {
        let entries = self.collect_matching_unsorted();
        self.sort_entries_top_k(entries, top_k)
    }

    fn sort_entries_top_k(
        &self,
        entries: Vec<Arc<Entry>>,
        top_k: Option<usize>,
    ) -> Vec<Arc<Entry>> {
        let sort_spec = self.effective_sort();
        match sort_spec {
            Some((field, dir)) => {
                let mut keyed: Vec<(FieldValue, Arc<Entry>)> = entries
                    .into_iter()
                    .map(|e| (resolve_query_field(self.graph, &e, &field), e))
                    .collect();
                let cmp = |(va, ea): &(FieldValue, Arc<Entry>),
                           (vb, eb): &(FieldValue, Arc<Entry>)| {
                    compare_values_for_sort(va, vb, dir).then_with(|| ea.id.cmp(&eb.id))
                };
                if let Some(k) = top_k
                    && k > 0
                    && k < keyed.len() / 2
                {
                    keyed.select_nth_unstable_by(k - 1, cmp);
                    keyed.truncate(k);
                }
                keyed.sort_by(cmp);
                keyed.into_iter().map(|(_, e)| e).collect()
            }
            None => {
                let mut sorted = entries;
                if let Some(k) = top_k
                    && k > 0
                    && k < sorted.len() / 2
                {
                    sorted.select_nth_unstable_by(k - 1, |a, b| a.id.cmp(&b.id));
                    sorted.truncate(k);
                }
                sorted.sort_by(|a, b| a.id.cmp(&b.id));
                sorted
            }
        }
    }

    fn effective_sort(&self) -> Option<(String, SortDirection)> {
        if let Some(ref explicit) = self.sort {
            return Some(explicit.clone());
        }
        if let Some(ref cols) = self.collections
            && cols.len() == 1
            && let Some(cfg) = self.graph.collections.get(&cols[0])
            && let Some(ref sort_field) = cfg.sort_field
        {
            return Some((sort_field.clone(), cfg.sort_dir));
        }
        None
    }

    fn collect_matching_unsorted(&self) -> Vec<Arc<Entry>> {
        let now = self.as_of.unwrap_or_else(Utc::now);

        // Fast single-pass path when `site_fallback` is false (covers ~99% of queries):
        // fuse collection, site, visibility, field predicates, and taxonomy filters before
        // cloning `Arc<Entry>` (zero intermediate `Vec` allocations).
        if !self.site_fallback || self.site.is_none() {
            let site_filter = self.site.as_deref();
            return match &self.collections {
                Some(cols) if cols.len() == 1 => {
                    let Some(ids) = self.graph.entries_by_collection.get(&cols[0]) else {
                        return Vec::new();
                    };
                    ids.iter()
                        .filter_map(|id| self.graph.entries_by_id.get(id))
                        .filter(|e| {
                            site_filter.is_none_or(|s| e.site == s)
                                && self.matches_visibility(e, now)
                                && self.matches_field_filters(e)
                                && self.matches_taxonomy_filters(e)
                        })
                        .cloned()
                        .collect()
                }
                Some(cols) => {
                    let mut seen_ids: HashSet<&str> = HashSet::new();
                    let mut out = Vec::new();
                    for col in cols {
                        if let Some(ids) = self.graph.entries_by_collection.get(col) {
                            for id in ids {
                                if seen_ids.insert(id.as_str())
                                    && let Some(e) = self.graph.entries_by_id.get(id)
                                    && site_filter.is_none_or(|s| e.site == s)
                                    && self.matches_visibility(e, now)
                                    && self.matches_field_filters(e)
                                    && self.matches_taxonomy_filters(e)
                                {
                                    out.push(Arc::clone(e));
                                }
                            }
                        }
                    }
                    out
                }
                None => self
                    .graph
                    .entries_by_id
                    .values()
                    .filter(|e| {
                        site_filter.is_none_or(|s| e.site == s)
                            && self.matches_visibility(e, now)
                            && self.matches_field_filters(e)
                            && self.matches_taxonomy_filters(e)
                    })
                    .cloned()
                    .collect(),
            };
        }

        // Multi-site fallback deduplication by lineage root ID.
        let visible: Vec<&Arc<Entry>> = match &self.collections {
            Some(cols) => {
                let mut seen_ids: HashSet<&str> = HashSet::new();
                let mut out = Vec::new();
                for col in cols {
                    if let Some(ids) = self.graph.entries_by_collection.get(col) {
                        for id in ids {
                            if seen_ids.insert(id.as_str())
                                && let Some(entry) = self.graph.entries_by_id.get(id)
                                && self.matches_visibility(entry, now)
                            {
                                out.push(entry);
                            }
                        }
                    }
                }
                out
            }
            None => self
                .graph
                .entries_by_id
                .values()
                .filter(|entry| self.matches_visibility(entry, now))
                .collect(),
        };

        let site = self.site.as_deref().unwrap();
        let chain = self.graph.resolve_site_fallback_chain(site);
        let mut seen_roots: HashSet<String> = HashSet::new();
        let mut resolved = Vec::new();

        for chain_site in &chain {
            let mut in_site: Vec<&Arc<Entry>> = visible
                .iter()
                .copied()
                .filter(|e| &e.site == chain_site)
                .collect();
            in_site.sort_by(|a, b| a.id.cmp(&b.id));

            for entry in in_site {
                let root_id = lineage_root_id(self.graph, entry);
                if seen_roots.insert(root_id)
                    && self.matches_field_filters(entry)
                    && self.matches_taxonomy_filters(entry)
                {
                    resolved.push(Arc::clone(entry));
                }
            }
        }
        resolved
    }

    fn matches_visibility(&self, entry: &Entry, now: DateTime<Utc>) -> bool {
        if !self.include_all_statuses {
            match &self.statuses {
                Some(allowed) => {
                    if !allowed.contains(&entry.status) {
                        return false;
                    }
                }
                None => {
                    if entry.status != EntryStatus::Published {
                        return false;
                    }
                }
            }
        }

        // Hide future-dated published posts unless `.include_future()` was explicitly requested.
        if !self.include_future
            && entry.status == EntryStatus::Published
            && let Some(pub_at) = entry.published_at
            && pub_at > now
        {
            return false;
        }

        true
    }

    fn matches_field_filters(&self, entry: &Entry) -> bool {
        for filter in &self.filters {
            let actual = resolve_query_field(self.graph, entry, &filter.field);
            let matched = match &filter.op {
                FilterOp::Eq(expected) => values_equal(&actual, expected),
                FilterOp::Neq(expected) => !values_equal(&actual, expected),
                FilterOp::Contains(needle) => value_contains(&actual, needle),
                FilterOp::In(allowed) => value_in(&actual, allowed),
                FilterOp::Gt(rhs) => {
                    compare_values_for_filter(&actual, rhs) == Some(Ordering::Greater)
                }
                FilterOp::Gte(rhs) => matches!(
                    compare_values_for_filter(&actual, rhs),
                    Some(Ordering::Greater | Ordering::Equal)
                ),
                FilterOp::Lt(rhs) => {
                    compare_values_for_filter(&actual, rhs) == Some(Ordering::Less)
                }
                FilterOp::Lte(rhs) => matches!(
                    compare_values_for_filter(&actual, rhs),
                    Some(Ordering::Less | Ordering::Equal)
                ),
            };
            if !matched {
                return false;
            }
        }
        true
    }

    fn matches_taxonomy_filters(&self, entry: &Entry) -> bool {
        for tf in &self.taxonomy_filters {
            if !self.entry_has_taxonomy_term(entry, &tf.taxonomy, &tf.term_slug) {
                return false;
            }
        }
        true
    }

    fn entry_has_taxonomy_term(&self, entry: &Entry, taxonomy: &str, term_slug: &str) -> bool {
        let handles = taxonomy_field_handles_for_entry(self.graph, entry, taxonomy);
        if handles.is_empty() {
            return false;
        }

        // Build set of acceptable reference tokens (the requested slug/ID plus any resolved Term ID/slug).
        let mut accepted: HashSet<String> = HashSet::new();
        accepted.insert(term_slug.to_owned());

        let site_chain = self.graph.resolve_site_fallback_chain(&entry.site);
        for candidate_site in &site_chain {
            if let Some(term) = self.graph.term_by_slug(taxonomy, candidate_site, term_slug) {
                accepted.insert(term.id.clone());
                accepted.insert(term.slug.clone());
            }
        }
        if let Some(term) = self.graph.term(term_slug)
            && term.taxonomy == taxonomy
        {
            accepted.insert(term.id.clone());
            accepted.insert(term.slug.clone());
        }

        for handle in handles {
            let val = self.graph.resolve_entry_field(entry, &handle);
            for raw_ref in extract_string_refs(&val) {
                if accepted.contains(raw_ref) {
                    return true;
                }
                if let Some(term) = self.graph.term(raw_ref)
                    && term.taxonomy == taxonomy
                    && (term.slug == term_slug || term.id == term_slug)
                {
                    return true;
                }
            }
        }

        false
    }
}

// =============================================================================
// Field Resolution, Lineage & Comparison Helpers
// =============================================================================

/// Resolves the lineage root entry ID by walking `entry.origin_id` with cycle protection.
fn lineage_root_id(graph: &ContentGraph, entry: &Entry) -> String {
    let mut visited: HashSet<&str> = HashSet::new();
    let mut current = entry;
    visited.insert(current.id.as_str());

    for _ in 0..MAX_LINEAGE_HOPS {
        let Some(oid) = current.origin_id.as_deref() else {
            break;
        };
        if !visited.insert(oid) {
            return visited
                .into_iter()
                .min()
                .unwrap_or(current.id.as_str())
                .to_owned();
        }
        let Some(parent) = graph.entries_by_id.get(oid) else {
            return oid.to_owned();
        };
        current = parent.as_ref();
    }

    current.id.clone()
}

/// Resolves a system field or Blueprint data field (with optional dot-path into nested maps).
fn resolve_query_field(graph: &ContentGraph, entry: &Entry, field: &str) -> FieldValue {
    match field {
        "id" => return FieldValue::String(entry.id.clone()),
        "slug" => return FieldValue::String(entry.slug.clone()),
        "uri" => {
            return entry
                .uri
                .as_ref()
                .map_or(FieldValue::Null, |u| FieldValue::String(u.clone()));
        }
        "collection" => return FieldValue::String(entry.collection.clone()),
        "blueprint" => return FieldValue::String(entry.blueprint.clone()),
        "site" => return FieldValue::String(entry.site.clone()),
        "status" => return FieldValue::String(entry.status.as_str().to_owned()),
        "published_at" => {
            return entry
                .published_at
                .map_or(FieldValue::Null, FieldValue::DateTime);
        }
        "updated_at" => return FieldValue::DateTime(entry.updated_at),
        "origin_id" => {
            return entry
                .origin_id
                .as_ref()
                .map_or(FieldValue::Null, |o| FieldValue::String(o.clone()));
        }
        "updated_by" => {
            return entry
                .updated_by
                .as_ref()
                .map_or(FieldValue::Null, |u| FieldValue::String(u.clone()));
        }
        _ => {}
    }

    if let Some((root_key, rest)) = field.split_once('.') {
        let mut current = graph.resolve_entry_field(entry, root_key);
        for segment in rest.split('.') {
            match current {
                FieldValue::Map(ref map) => {
                    let Some(next) = map.get(segment) else {
                        return FieldValue::Null;
                    };
                    current = next.clone();
                }
                _ => return FieldValue::Null,
            }
        }
        current
    } else {
        graph.resolve_entry_field(entry, field)
    }
}

fn taxonomy_field_handles_for_entry(
    graph: &ContentGraph,
    entry: &Entry,
    taxonomy: &str,
) -> Vec<String> {
    let mut handles = Vec::new();

    if let Some(bp) = graph.blueprint_for_entry(entry)
        && let Some(resolved) = graph.resolved_fields_for_blueprint(bp)
    {
        for rf in resolved.iter() {
            if rf.field.field_type != FieldType::Terms {
                continue;
            }
            let configured_taxonomies: Vec<&str> = rf
                .field
                .config
                .get("taxonomies")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();

            let targets_taxonomy = if configured_taxonomies.is_empty() {
                rf.field.handle == taxonomy
            } else {
                configured_taxonomies.contains(&taxonomy)
            };

            if targets_taxonomy && !handles.contains(&rf.field.handle) {
                handles.push(rf.field.handle.clone());
            }
        }
    }

    if handles.is_empty() {
        handles.push(taxonomy.to_owned());
    }

    handles
}

fn extract_string_refs(val: &FieldValue) -> Vec<&str> {
    match val {
        FieldValue::String(s) if !s.trim().is_empty() => vec![s.as_str()],
        FieldValue::List(items) => items
            .iter()
            .filter_map(|item| match item {
                FieldValue::String(s) if !s.trim().is_empty() => Some(s.as_str()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Exact comparison between `i64` and finite `f64` with zero precision loss across the full `i64` range.
fn compare_int_float(i: i64, f: f64) -> Option<Ordering> {
    if !f.is_finite() {
        return None;
    }
    // `-2^63` and `+2^63` are exact IEEE-754 f64 values.
    const MIN_I64_F64: f64 = -9_223_372_036_854_775_808.0;
    const MAX_I64_EXCLUSIVE_F64: f64 = 9_223_372_036_854_775_808.0;

    if f < MIN_I64_F64 {
        return Some(Ordering::Greater);
    }
    if f >= MAX_I64_EXCLUSIVE_F64 {
        return Some(Ordering::Less);
    }

    // For all finite floats in [-2^63, 2^63), `f.trunc()` fits losslessly in `i64`.
    #[allow(clippy::cast_possible_truncation)]
    let trunc = f.trunc() as i64;
    match i.cmp(&trunc) {
        Ordering::Less => Some(Ordering::Less),
        Ordering::Greater => Some(Ordering::Greater),
        Ordering::Equal => {
            let frac = f.fract();
            if frac > 0.0 {
                Some(Ordering::Less)
            } else if frac < 0.0 {
                Some(Ordering::Greater)
            } else {
                Some(Ordering::Equal)
            }
        }
    }
}

fn parse_strict_iso_date(s: &str) -> Option<NaiveDate> {
    let b = s.as_bytes();
    if b.len() != 10
        || b[4] != b'-'
        || b[7] != b'-'
        || !b[0..4].iter().all(u8::is_ascii_digit)
        || !b[5..7].iter().all(u8::is_ascii_digit)
        || !b[8..10].iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()
}

fn parse_rfc3339_utc(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|parsed| parsed.with_timezone(&Utc))
}

fn values_equal(a: &FieldValue, b: &FieldValue) -> bool {
    match (a, b) {
        (FieldValue::Null, FieldValue::Null) => true,
        (FieldValue::Bool(x), FieldValue::Bool(y)) => x == y,
        (FieldValue::Integer(x), FieldValue::Integer(y)) => x == y,
        (FieldValue::Float(x), FieldValue::Float(y)) => x.is_finite() && y.is_finite() && x == y,
        (FieldValue::Integer(x), FieldValue::Float(y)) => {
            compare_int_float(*x, *y) == Some(Ordering::Equal)
        }
        (FieldValue::Float(x), FieldValue::Integer(y)) => {
            compare_int_float(*y, *x) == Some(Ordering::Equal)
        }
        (FieldValue::Date(x), FieldValue::Date(y)) => x == y,
        (FieldValue::DateTime(x), FieldValue::DateTime(y)) => x == y,
        (FieldValue::Date(_), FieldValue::DateTime(_))
        | (FieldValue::DateTime(_), FieldValue::Date(_))
        | (FieldValue::Date(_), FieldValue::String(_))
        | (FieldValue::String(_), FieldValue::Date(_))
        | (FieldValue::DateTime(_), FieldValue::String(_))
        | (FieldValue::String(_), FieldValue::DateTime(_)) => {
            compare_values_for_filter(a, b) == Some(Ordering::Equal)
        }
        (FieldValue::String(x), FieldValue::String(y)) => x == y,
        (FieldValue::List(x), FieldValue::List(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(xi, yi)| values_equal(xi, yi))
        }
        _ => a == b,
    }
}

fn value_contains(actual: &FieldValue, needle: &FieldValue) -> bool {
    match (actual, needle) {
        (FieldValue::String(haystack), FieldValue::String(sub)) => {
            haystack.to_lowercase().contains(&sub.to_lowercase())
        }
        (FieldValue::List(items), target) => items.iter().any(|item| values_equal(item, target)),
        (FieldValue::Aesop(_) | FieldValue::Replicator(_), FieldValue::String(sub)) => actual
            .as_plain_text()
            .to_lowercase()
            .contains(&sub.to_lowercase()),
        _ => false,
    }
}

fn value_in(actual: &FieldValue, allowed: &[FieldValue]) -> bool {
    if allowed.is_empty() {
        return false;
    }
    match actual {
        FieldValue::List(items) => items
            .iter()
            .any(|item| allowed.iter().any(|cand| values_equal(item, cand))),
        scalar => allowed.iter().any(|cand| values_equal(scalar, cand)),
    }
}

fn compare_values_for_filter(a: &FieldValue, b: &FieldValue) -> Option<Ordering> {
    match (a, b) {
        (FieldValue::Integer(x), FieldValue::Integer(y)) => Some(x.cmp(y)),
        (FieldValue::Float(x), FieldValue::Float(y)) => {
            if x.is_finite() && y.is_finite() {
                x.partial_cmp(y)
            } else {
                None
            }
        }
        (FieldValue::Integer(x), FieldValue::Float(y)) => compare_int_float(*x, *y),
        (FieldValue::Float(x), FieldValue::Integer(y)) => {
            compare_int_float(*y, *x).map(Ordering::reverse)
        }
        (FieldValue::Date(x), FieldValue::Date(y)) => Some(x.cmp(y)),
        (FieldValue::DateTime(x), FieldValue::DateTime(y)) => Some(x.cmp(y)),
        (FieldValue::Date(x), FieldValue::DateTime(y)) => {
            x.and_hms_opt(0, 0, 0).map(|dt| dt.and_utc().cmp(y))
        }
        (FieldValue::DateTime(x), FieldValue::Date(y)) => {
            y.and_hms_opt(0, 0, 0).map(|dt| x.cmp(&dt.and_utc()))
        }
        (FieldValue::Date(d), FieldValue::String(s)) => {
            if let Some(other) = parse_strict_iso_date(s) {
                Some(d.cmp(&other))
            } else if let Some(other_dt) = parse_rfc3339_utc(s) {
                d.and_hms_opt(0, 0, 0).map(|dt| dt.and_utc().cmp(&other_dt))
            } else {
                None
            }
        }
        (FieldValue::String(s), FieldValue::Date(d)) => {
            if let Some(other) = parse_strict_iso_date(s) {
                Some(other.cmp(d))
            } else if let Some(other_dt) = parse_rfc3339_utc(s) {
                d.and_hms_opt(0, 0, 0).map(|dt| other_dt.cmp(&dt.and_utc()))
            } else {
                None
            }
        }
        (FieldValue::DateTime(dt), FieldValue::String(s)) => {
            if let Some(other) = parse_rfc3339_utc(s) {
                Some(dt.cmp(&other))
            } else if let Some(other_date) = parse_strict_iso_date(s) {
                other_date
                    .and_hms_opt(0, 0, 0)
                    .map(|other_dt| dt.cmp(&other_dt.and_utc()))
            } else {
                None
            }
        }
        (FieldValue::String(s), FieldValue::DateTime(dt)) => {
            if let Some(other) = parse_rfc3339_utc(s) {
                Some(other.cmp(dt))
            } else if let Some(other_date) = parse_strict_iso_date(s) {
                other_date
                    .and_hms_opt(0, 0, 0)
                    .map(|other_dt| other_dt.and_utc().cmp(dt))
            } else {
                None
            }
        }
        (FieldValue::String(x), FieldValue::String(y)) => Some(x.cmp(y)),
        (FieldValue::Bool(x), FieldValue::Bool(y)) => Some(x.cmp(y)),
        _ => None,
    }
}

const fn sort_type_rank(val: &FieldValue) -> u8 {
    match val {
        FieldValue::Bool(_) => 1,
        FieldValue::Integer(_) | FieldValue::Float(_) => 2,
        FieldValue::Date(_) | FieldValue::DateTime(_) => 3,
        FieldValue::String(_) => 4,
        FieldValue::List(_) => 5,
        FieldValue::Map(_) => 6,
        FieldValue::Aesop(_) => 7,
        FieldValue::Replicator(_) => 8,
        FieldValue::Null => 9,
    }
}

/// Deterministic total ordering for sorting entries (`Null` values always sort last).
fn compare_values_for_sort(a: &FieldValue, b: &FieldValue, dir: SortDirection) -> Ordering {
    match (a, b) {
        (FieldValue::Null, FieldValue::Null) => return Ordering::Equal,
        (FieldValue::Null, _) => return Ordering::Greater,
        (_, FieldValue::Null) => return Ordering::Less,
        _ => {}
    }

    // Only delegate to `compare_values_for_filter` within the same `sort_type_rank` so
    // cross-type comparisons (e.g. `Date` vs `String`) preserve a strict total order.
    let base = if sort_type_rank(a) == sort_type_rank(b) {
        compare_values_for_filter(a, b)
    } else {
        None
    }
    .unwrap_or_else(|| {
        sort_type_rank(a)
            .cmp(&sort_type_rank(b))
            .then_with(|| a.as_plain_text().cmp(&b.as_plain_text()))
    });

    match dir {
        SortDirection::Asc => base,
        SortDirection::Desc => base.reverse(),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use chrono::{Duration, TimeZone};
    use tempfile::TempDir;

    use crate::config::{SiteConfig, StokeConfig};

    use super::*;

    fn write_file(root: &Path, rel: &str, contents: &str) {
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap();
    }

    fn multi_site_config() -> StokeConfig {
        StokeConfig {
            sites: vec![
                SiteConfig {
                    handle: "en".to_owned(),
                    name: "English".to_owned(),
                    locale: "en".to_owned(),
                    og_locale: None,
                    url_prefix: "/".to_owned(),
                    url: "https://example.com".to_owned(),
                    default: true,
                    fallback_site: None,
                },
                SiteConfig {
                    handle: "fr".to_owned(),
                    name: "French".to_owned(),
                    locale: "fr".to_owned(),
                    og_locale: None,
                    url_prefix: "/fr".to_owned(),
                    url: "https://example.com".to_owned(),
                    default: false,
                    fallback_site: Some("en".to_owned()),
                },
                SiteConfig {
                    handle: "fr_ca".to_owned(),
                    name: "French Canada".to_owned(),
                    locale: "fr-CA".to_owned(),
                    og_locale: None,
                    url_prefix: "/fr-ca".to_owned(),
                    url: "https://example.com".to_owned(),
                    default: false,
                    fallback_site: Some("fr".to_owned()),
                },
            ],
            ..StokeConfig::default()
        }
    }

    async fn build_fixture_graph() -> (TempDir, ContentGraph) {
        let dir = TempDir::new().unwrap();
        let root = dir.path();

        // Blueprint for articles with localizable and non-localizable fields + taxonomy terms.
        write_file(
            root,
            "blueprints/collections/articles/article.yaml",
            r#"handle: article
namespace: collections/articles
title: Article
sections:
  main:
    display: Main
    fields:
      - handle: title
        display: Title
        type: text
        required: true
        localizable: true
      - handle: slug
        display: Slug
        type: slug
      - handle: category
        display: Category
        type: select
        localizable: false
        config:
          options: ["rust", "design", "cms"]
      - handle: featured
        display: Featured
        type: toggle
        localizable: false
        default: false
      - handle: rating
        display: Rating
        type: number
        localizable: false
      - handle: tags
        display: Tags
        type: terms
        localizable: false
        config:
          taxonomies: ["tags"]
      - handle: topics
        display: Topics
        type: terms
        localizable: false
        config:
          taxonomies: ["topics"]
"#,
        );

        write_file(
            root,
            "content/collections/articles/collection.yaml",
            r#"title: Articles
route: /articles/{slug}
dated: true
sort_field: published_at
sort_dir: desc
default_blueprint: collections/articles/article
taxonomies:
  - tags
  - topics
sites:
  - en
  - fr
  - fr_ca
"#,
        );

        write_file(
            root,
            "content/taxonomies/tags/taxonomy.yaml",
            "title: Tags\nroute: /tags/{slug}\n",
        );
        write_file(
            root,
            "content/taxonomies/tags/rust.yaml",
            "id: term-tag-rust\ntitle: Rust\n",
        );
        write_file(
            root,
            "content/taxonomies/tags/cms.yaml",
            "id: term-tag-cms\ntitle: CMS\n",
        );
        write_file(
            root,
            "content/taxonomies/topics/taxonomy.yaml",
            "title: Topics\nroute: /topics/{slug}\n",
        );
        write_file(
            root,
            "content/taxonomies/topics/architecture.yaml",
            "id: term-topic-arch\ntitle: Architecture\n",
        );

        // Published entries across dates in `en`.
        write_file(
            root,
            "content/collections/articles/2026-01-10.alpha-rust.md",
            r#"---
id: art-1
title: Alpha Rust Guide
slug: alpha-rust
status: published
published_at: 2026-01-10T10:00:00Z
category: rust
featured: true
rating: 5
tags:
  - rust
  - cms
topics:
  - term-topic-arch
---
Intro body.
"#,
        );

        write_file(
            root,
            "content/collections/articles/2026-02-15.beta-design.md",
            r#"---
id: art-2
title: Beta Design Tokens
slug: beta-design
status: published
published_at: 2026-02-15T12:00:00Z
category: design
featured: false
rating: 3.5
tags:
  - cms
---
Design body.
"#,
        );

        write_file(
            root,
            "content/collections/articles/2026-03-20.gamma-cms.md",
            r#"---
id: art-3
title: Gamma CMS Engine
slug: gamma-cms
status: published
published_at: 2026-03-20T08:00:00Z
category: cms
featured: true
rating: 4
tags:
  - rust
---
Engine body.
"#,
        );

        // Future-dated published entry (should be hidden on default public queries).
        write_file(
            root,
            "content/collections/articles/2099-05-01.future-post.md",
            r#"---
id: art-future
title: Future Announcement
slug: future-post
status: published
published_at: 2099-05-01T00:00:00Z
category: rust
featured: true
rating: 5
---
Coming soon.
"#,
        );

        // Scheduled entry (status = scheduled).
        write_file(
            root,
            "content/collections/articles/2099-06-01.scheduled-post.md",
            r#"---
id: art-scheduled
title: Scheduled Launch
slug: scheduled-post
status: scheduled
published_at: 2099-06-01T00:00:00Z
category: cms
rating: 4
---
Scheduled body.
"#,
        );

        // Draft entry.
        write_file(
            root,
            "content/collections/articles/2026-03-25.draft-post.md",
            r#"---
id: art-draft
title: Draft Notes
slug: draft-post
status: draft
category: rust
rating: 2
---
WIP.
"#,
        );

        // French localized translation of `art-1` (inherits non-localizable `featured`, `category`, `rating`, `tags`).
        write_file(
            root,
            "content/collections/articles/fr/2026-01-10.alpha-rust-fr.md",
            r#"---
id: art-1-fr
origin_id: art-1
title: Guide Rust Alpha
slug: alpha-rust-fr
status: published
published_at: 2026-01-10T10:00:00Z
---
Version francaise.
"#,
        );

        // French Canada translation of `art-1-fr` (2-hop lineage to root `art-1`).
        write_file(
            root,
            "content/collections/articles/fr_ca/2026-01-10.alpha-rust-fr-ca.md",
            r#"---
id: art-1-fr-ca
origin_id: art-1-fr
title: Guide Rust Alpha QC
slug: alpha-rust-fr-ca
status: published
published_at: 2026-01-10T10:00:00Z
---
Version quebecoise.
"#,
        );

        let graph = ContentGraph::build(root, multi_site_config()).await.unwrap();
        (dir, graph)
    }

    #[tokio::test]
    async fn filters_with_eq_neq_contains_in_gt_lt_and_int_float_parity() {
        let (_dir, graph) = build_fixture_graph().await;
        let now = Utc.with_ymd_and_hms(2026, 4, 1, 0, 0, 0).unwrap();

        // eq + neq
        let rust_featured = EntryQuery::new(&graph)
            .collection("articles")
            .site("en")
            .as_of(now)
            .where_eq("category", FieldValue::String("rust".into()))
            .where_eq("featured", FieldValue::Bool(true))
            .get();
        assert_eq!(rust_featured.len(), 1);
        assert_eq!(rust_featured[0].id, "art-1");

        let non_design = EntryQuery::new(&graph)
            .collection("articles")
            .site("en")
            .as_of(now)
            .where_neq("category", FieldValue::String("design".into()))
            .get();
        let ids: Vec<&str> = non_design.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec!["art-3", "art-1"]);

        // contains (case-insensitive substring on String + membership on List)
        let contains_title = EntryQuery::new(&graph)
            .collection("articles")
            .site("en")
            .as_of(now)
            .where_contains("title", FieldValue::String("design".into()))
            .get();
        assert_eq!(contains_title.len(), 1);
        assert_eq!(contains_title[0].id, "art-2");

        let contains_tag = EntryQuery::new(&graph)
            .collection("articles")
            .site("en")
            .as_of(now)
            .where_contains("tags", FieldValue::String("rust".into()))
            .get();
        let tag_ids: Vec<&str> = contains_tag.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(tag_ids, vec!["art-3", "art-1"]);

        // where_in
        let in_cats = EntryQuery::new(&graph)
            .collection("articles")
            .site("en")
            .as_of(now)
            .where_in(
                "category",
                vec![
                    FieldValue::String("rust".into()),
                    FieldValue::String("design".into()),
                ],
            )
            .get();
        let in_ids: Vec<&str> = in_cats.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(in_ids, vec!["art-2", "art-1"]);

        // gt / gte / lt / lte across Integer and Float values
        let rating_gt_3_5 = EntryQuery::new(&graph)
            .collection("articles")
            .site("en")
            .as_of(now)
            .where_gt("rating", FieldValue::Float(3.5))
            .sort_by("rating", SortDirection::Asc)
            .get();
        assert_eq!(
            rating_gt_3_5.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            vec!["art-3", "art-1"]
        );

        let rating_lte_4 = EntryQuery::new(&graph)
            .collection("articles")
            .site("en")
            .as_of(now)
            .where_lte("rating", FieldValue::Float(4.0))
            .sort_by("rating", SortDirection::Asc)
            .get();
        assert_eq!(
            rating_lte_4.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            vec!["art-2", "art-3"]
        );

        let rating_lt_4 = EntryQuery::new(&graph)
            .collection("articles")
            .site("en")
            .as_of(now)
            .where_lt("rating", FieldValue::Integer(4))
            .get();
        assert_eq!(rating_lt_4.len(), 1);
        assert_eq!(rating_lt_4[0].id, "art-2");
    }

    #[tokio::test]
    async fn taxonomy_and_intersection_resolves_slugs_and_term_ids() {
        let (_dir, graph) = build_fixture_graph().await;
        let now = Utc.with_ymd_and_hms(2026, 4, 1, 0, 0, 0).unwrap();

        // Single taxonomy match by slug
        let rust_posts = EntryQuery::new(&graph)
            .collection("articles")
            .site("en")
            .as_of(now)
            .where_taxonomy("tags", "rust")
            .get();
        assert_eq!(
            rust_posts.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            vec!["art-3", "art-1"]
        );

        // Chained AND intersection across two terms in same taxonomy (`rust` AND `cms`)
        let both_tags = EntryQuery::new(&graph)
            .collection("articles")
            .site("en")
            .as_of(now)
            .where_taxonomy("tags", "rust")
            .where_taxonomy("tags", "cms")
            .get();
        assert_eq!(both_tags.len(), 1);
        assert_eq!(both_tags[0].id, "art-1");

        // Cross-taxonomy intersection where entry stores Term ID (`term-topic-arch`) but query uses slug (`architecture`)
        let cross_tax = EntryQuery::new(&graph)
            .collection("articles")
            .site("en")
            .as_of(now)
            .where_taxonomy("tags", "rust")
            .where_taxonomy("topics", "architecture")
            .get();
        assert_eq!(cross_tax.len(), 1);
        assert_eq!(cross_tax[0].id, "art-1");

        // Non-matching intersection returns empty
        let empty = EntryQuery::new(&graph)
            .collection("articles")
            .site("en")
            .as_of(now)
            .where_taxonomy("tags", "cms")
            .where_taxonomy("topics", "nonexistent")
            .get();
        assert!(empty.is_empty());
    }

    #[tokio::test]
    async fn date_ordered_pagination_and_edge_cases() {
        let (_dir, graph) = build_fixture_graph().await;
        let now = Utc.with_ymd_and_hms(2026, 4, 1, 0, 0, 0).unwrap();

        // Collection default sort is `published_at desc`: art-3 (Mar), art-2 (Feb), art-1 (Jan)
        let page1 = EntryQuery::new(&graph)
            .collection("articles")
            .site("en")
            .as_of(now)
            .paginate(1, 2);
        assert_eq!(page1.total, 3);
        assert_eq!(page1.page, 1);
        assert_eq!(page1.per_page, 2);
        assert_eq!(page1.total_pages, 2);
        assert!(!page1.has_prev);
        assert!(page1.has_next);
        assert_eq!(
            page1.items.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            vec!["art-3", "art-2"]
        );

        let page2 = EntryQuery::new(&graph)
            .collection("articles")
            .site("en")
            .as_of(now)
            .paginate(2, 2);
        assert_eq!(page2.total, 3);
        assert_eq!(page2.page, 2);
        assert_eq!(page2.total_pages, 2);
        assert!(page2.has_prev);
        assert!(!page2.has_next);
        assert_eq!(
            page2.items.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            vec!["art-1"]
        );

        // Out-of-bounds page and clamping page=0, per_page=0
        let page0 = EntryQuery::new(&graph)
            .collection("articles")
            .site("en")
            .as_of(now)
            .paginate(0, 0);
        assert_eq!(page0.page, 1);
        assert_eq!(page0.per_page, 1);
        assert_eq!(page0.total_pages, 3);
        assert_eq!(page0.items.len(), 1);
        assert_eq!(page0.items[0].id, "art-3");

        // Empty query pagination
        let empty = EntryQuery::new(&graph)
            .collection("articles")
            .site("en")
            .where_eq("category", FieldValue::String("none".into()))
            .paginate(1, 10);
        assert_eq!(empty.total, 0);
        assert_eq!(empty.total_pages, 0);
        assert!(!empty.has_prev);
        assert!(!empty.has_next);
        assert!(empty.items.is_empty());

        // Limit + offset + first + count
        let q = EntryQuery::new(&graph)
            .collection("articles")
            .site("en")
            .as_of(now)
            .offset(1)
            .limit(1);
        assert_eq!(q.count(), 3);
        assert_eq!(q.get().iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), vec!["art-2"]);
        assert_eq!(q.first().unwrap().id, "art-2");
    }

    #[tokio::test]
    async fn hides_draft_scheduled_and_future_posts_by_default() {
        let (_dir, graph) = build_fixture_graph().await;
        let now = Utc.with_ymd_and_hms(2026, 4, 1, 0, 0, 0).unwrap();

        // Default public query excludes draft, scheduled, and future-dated published posts
        let public = EntryQuery::new(&graph)
            .collection("articles")
            .site("en")
            .as_of(now)
            .get();
        let public_ids: Vec<&str> = public.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(public_ids, vec!["art-3", "art-2", "art-1"]);

        // `.include_future()` reveals future-dated published post (still excludes draft & scheduled)
        let with_future = EntryQuery::new(&graph)
            .collection("articles")
            .site("en")
            .as_of(now)
            .include_future()
            .get();
        assert_eq!(
            with_future.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            vec!["art-future", "art-3", "art-2", "art-1"]
        );

        // `.as_of(2099-05-02)` also reveals `art-future` without `.include_future()`
        let future_now = Utc.with_ymd_and_hms(2099, 5, 2, 0, 0, 0).unwrap();
        let time_traveled = EntryQuery::new(&graph)
            .collection("articles")
            .site("en")
            .as_of(future_now)
            .get();
        assert!(time_traveled.iter().any(|e| e.id == "art-future"));
        assert!(!time_traveled.iter().any(|e| e.id == "art-scheduled"));

        // Explicit `.status(EntryStatus::Scheduled)` returns scheduled entries even with future dates
        let scheduled = EntryQuery::new(&graph)
            .collection("articles")
            .site("en")
            .as_of(now)
            .status(EntryStatus::Scheduled)
            .get();
        assert_eq!(scheduled.len(), 1);
        assert_eq!(scheduled[0].id, "art-scheduled");

        // `.include_drafts().include_future()` returns all 6 entries in `en`
        let all_en = EntryQuery::new(&graph)
            .collection("articles")
            .site("en")
            .as_of(now + Duration::seconds(1))
            .include_drafts()
            .include_future()
            .get();
        assert_eq!(all_en.len(), 6);
    }

    #[tokio::test]
    async fn multi_site_fallback_deduplicates_lineage_and_filters_inherited_fields() {
        let (_dir, graph) = build_fixture_graph().await;
        let now = Utc.with_ymd_and_hms(2026, 4, 1, 0, 0, 0).unwrap();

        // Without fallback: `fr` only has its 1 localized entry `art-1-fr`.
        let strict_fr = EntryQuery::new(&graph)
            .collection("articles")
            .site("fr")
            .as_of(now)
            .get();
        assert_eq!(
            strict_fr.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            vec!["art-1-fr"]
        );

        // With fallback on `fr` (`fr -> en`):
        // `art-1-fr` overrides `art-1` (no duplicate!), while `art-2` and `art-3` fall back from `en`.
        let fallback_fr = EntryQuery::new(&graph)
            .collection("articles")
            .site("fr")
            .with_site_fallback(true)
            .as_of(now)
            .get();
        assert_eq!(
            fallback_fr.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            vec!["art-3", "art-2", "art-1-fr"]
        );

        // With fallback on `fr_ca` (`fr_ca -> fr -> en`):
        // `art-1-fr-ca` wins lineage `art-1` (suppressing both `art-1-fr` and `art-1`!).
        let fallback_fr_ca = EntryQuery::new(&graph)
            .collection("articles")
            .site("fr_ca")
            .fallback_to_origin()
            .as_of(now)
            .get();
        assert_eq!(
            fallback_fr_ca
                .iter()
                .map(|e| e.id.as_str())
                .collect::<Vec<_>>(),
            vec!["art-3", "art-2", "art-1-fr-ca"]
        );

        // Filtering on non-localizable field (`featured == true` and taxonomy `tags: rust`)
        // works transparently on `art-1-fr-ca` via `resolve_entry_field` inheritance!
        let fr_ca_featured_rust = EntryQuery::new(&graph)
            .collection("articles")
            .site("fr_ca")
            .with_site_fallback(true)
            .as_of(now)
            .where_eq("featured", FieldValue::Bool(true))
            .where_taxonomy("tags", "rust")
            .get();
        assert_eq!(
            fr_ca_featured_rust
                .iter()
                .map(|e| e.id.as_str())
                .collect::<Vec<_>>(),
            vec!["art-3", "art-1-fr-ca"]
        );
    }

    #[test]
    fn compare_int_float_is_exact_near_i64_bounds() {
        assert_eq!(compare_int_float(42, 42.0), Some(Ordering::Equal));
        assert_eq!(compare_int_float(42, 42.5), Some(Ordering::Less));
        assert_eq!(compare_int_float(42, 41.9), Some(Ordering::Greater));
        assert_eq!(compare_int_float(-5, -5.5), Some(Ordering::Greater));
        assert_eq!(compare_int_float(i64::MAX, 9_223_372_036_854_775_808.0), Some(Ordering::Less));
        assert_eq!(compare_int_float(i64::MIN, -9_223_372_036_854_775_808.0), Some(Ordering::Equal));
        assert_eq!(compare_int_float(0, f64::NAN), None);
        assert_eq!(compare_int_float(0, f64::INFINITY), None);
    }

    #[tokio::test]
    async fn date_and_datetime_range_filters_support_string_operands() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();

        write_file(
            root,
            "blueprints/collections/events/event.yaml",
            r#"handle: event
namespace: collections/events
title: Event
sections:
  main:
    display: Main
    fields:
      - handle: title
        display: Title
        type: text
        required: true
      - handle: publish_date
        display: Publish Date
        type: date
"#,
        );
        write_file(
            root,
            "content/collections/events/collection.yaml",
            "title: Events\nroute: /events/{slug}\ndefault_blueprint: collections/events/event\n",
        );

        write_file(
            root,
            "content/collections/events/early.md",
            r#"---
id: ev-1
title: Early Event
slug: early
status: published
published_at: 2026-11-15T12:00:00Z
publish_date: 2026-12-05
---
"#,
        );
        write_file(
            root,
            "content/collections/events/mid.md",
            r#"---
id: ev-2
title: Mid Event
slug: mid
status: published
published_at: 2026-12-01T00:00:00Z
publish_date: 2026-12-09
---
"#,
        );
        write_file(
            root,
            "content/collections/events/late.md",
            r#"---
id: ev-3
title: Late Event
slug: late
status: published
published_at: 2026-12-20T18:30:00Z
publish_date: 2026-12-15
---
"#,
        );

        let graph = ContentGraph::build(root, StokeConfig::default())
            .await
            .unwrap();
        let now = Utc.with_ymd_and_hms(2027, 1, 1, 0, 0, 0).unwrap();

        // DateTime field (`published_at`) compared with RFC 3339 String via `where_gte`
        let dec_onwards = EntryQuery::new(&graph)
            .collection("events")
            .as_of(now)
            .where_gte(
                "published_at",
                FieldValue::String("2026-12-01T00:00:00Z".into()),
            )
            .sort_by("published_at", SortDirection::Asc)
            .get();
        assert_eq!(
            dec_onwards.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            vec!["ev-2", "ev-3"]
        );

        // Date field (`publish_date`) compared with strict ISO `YYYY-MM-DD` String via `where_lt`
        let before_dec_10 = EntryQuery::new(&graph)
            .collection("events")
            .as_of(now)
            .where_lt("publish_date", FieldValue::String("2026-12-10".into()))
            .sort_by("publish_date", SortDirection::Asc)
            .get();
        assert_eq!(
            before_dec_10
                .iter()
                .map(|e| e.id.as_str())
                .collect::<Vec<_>>(),
            vec!["ev-1", "ev-2"]
        );

        // Combined DateTime + Date string range predicates
        let window = EntryQuery::new(&graph)
            .collection("events")
            .as_of(now)
            .where_gte(
                "published_at",
                FieldValue::String("2026-12-01T00:00:00Z".into()),
            )
            .where_lt("publish_date", FieldValue::String("2026-12-10".into()))
            .get();
        assert_eq!(
            window.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            vec!["ev-2"]
        );

        // Non-strict or invalid date strings return None (no accidental lexicographical match)
        let d = NaiveDate::from_ymd_opt(2026, 12, 10).unwrap();
        let dt = Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap();
        assert_eq!(
            compare_values_for_filter(&FieldValue::Date(d), &FieldValue::String("2026-12-5".into())),
            None
        );
        assert_eq!(
            compare_values_for_filter(&FieldValue::Date(d), &FieldValue::String("not-a-date".into())),
            None
        );
        assert_eq!(
            compare_values_for_filter(
                &FieldValue::String("2026-12-01T00:00:00Z".into()),
                &FieldValue::DateTime(dt),
            ),
            Some(Ordering::Equal)
        );
        assert_eq!(
            compare_values_for_filter(
                &FieldValue::String("2026-12-05".into()),
                &FieldValue::Date(d),
            ),
            Some(Ordering::Less)
        );
    }

    #[tokio::test]
    async fn cross_type_date_datetime_string_eq_matches_gte_and_lte() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();

        write_file(
            root,
            "blueprints/collections/events/event.yaml",
            r#"handle: event
namespace: collections/events
title: Event
sections:
  main:
    display: Main
    fields:
      - handle: title
        display: Title
        type: text
        required: true
      - handle: event_date
        display: Event Date
        type: date
"#,
        );
        write_file(
            root,
            "content/collections/events/collection.yaml",
            "title: Events\nroute: /events/{slug}\ndefault_blueprint: collections/events/event\n",
        );
        write_file(
            root,
            "content/collections/events/midnight.md",
            r#"---
id: ev-midnight
title: Midnight Launch
slug: midnight
status: published
published_at: 2026-12-01T00:00:00Z
event_date: 2026-12-01
---
"#,
        );
        write_file(
            root,
            "content/collections/events/noon.md",
            r#"---
id: ev-noon
title: Noon Launch
slug: noon
status: published
published_at: 2026-12-01T12:00:00Z
event_date: 2026-12-02
---
"#,
        );

        let graph = ContentGraph::build(root, StokeConfig::default())
            .await
            .unwrap();
        let now = Utc.with_ymd_and_hms(2027, 1, 1, 0, 0, 0).unwrap();
        let dec_1_date = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let dec_1_midnight = Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap();

        // `where_eq` with ISO date String against DateTime field matches identically to `where_gte` + `where_lte`.
        let eq_str_hits = EntryQuery::new(&graph)
            .collection("events")
            .as_of(now)
            .where_eq("published_at", FieldValue::String("2026-12-01".into()))
            .get();
        let range_str_hits = EntryQuery::new(&graph)
            .collection("events")
            .as_of(now)
            .where_gte("published_at", FieldValue::String("2026-12-01".into()))
            .where_lte("published_at", FieldValue::String("2026-12-01".into()))
            .get();
        assert_eq!(
            eq_str_hits.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            vec!["ev-midnight"]
        );
        assert_eq!(
            eq_str_hits.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            range_str_hits
                .iter()
                .map(|e| e.id.as_str())
                .collect::<Vec<_>>()
        );

        // `where_eq` matches `Date(2026-12-01)` against `DateTime(2026-12-01T00:00:00Z)` and vice versa.
        let eq_date_vs_dt = EntryQuery::new(&graph)
            .collection("events")
            .as_of(now)
            .where_eq("published_at", FieldValue::Date(dec_1_date))
            .get();
        assert_eq!(
            eq_date_vs_dt
                .iter()
                .map(|e| e.id.as_str())
                .collect::<Vec<_>>(),
            vec!["ev-midnight"]
        );

        let eq_dt_vs_date = EntryQuery::new(&graph)
            .collection("events")
            .as_of(now)
            .where_eq("event_date", FieldValue::DateTime(dec_1_midnight))
            .get();
        assert_eq!(
            eq_dt_vs_date
                .iter()
                .map(|e| e.id.as_str())
                .collect::<Vec<_>>(),
            vec!["ev-midnight"]
        );
    }

    #[tokio::test]
    async fn site_fallback_deduplicates_cyclic_origins_and_deleted_origin_siblings() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();

        write_file(
            root,
            "blueprints/collections/articles/article.yaml",
            r#"handle: article
namespace: collections/articles
title: Article
sections:
  main:
    display: Main
    fields:
      - handle: title
        display: Title
        type: text
        required: true
"#,
        );
        write_file(
            root,
            "content/collections/articles/collection.yaml",
            r#"title: Articles
route: /articles/{slug}
default_blueprint: collections/articles/article
sites:
  - en
  - fr
  - fr_ca
"#,
        );

        // 1. Cyclic `origin_id`: `cyc-a` (en) <-> `cyc-b` (fr)
        write_file(
            root,
            "content/collections/articles/cyc-a.md",
            r#"---
id: cyc-a
origin_id: cyc-b
title: Cyclic EN
slug: cyc-a
status: published
published_at: 2026-01-10T00:00:00Z
---
"#,
        );
        write_file(
            root,
            "content/collections/articles/fr/cyc-b.md",
            r#"---
id: cyc-b
origin_id: cyc-a
title: Cyclic FR
slug: cyc-b
status: published
published_at: 2026-01-10T00:00:00Z
---
"#,
        );

        // 2. Deleted-origin sibling translations: both `sib-fr` and `sib-fr-ca` point to missing `deleted-origin`.
        write_file(
            root,
            "content/collections/articles/fr/sib-fr.md",
            r#"---
id: sib-fr
origin_id: deleted-origin
title: Sibling FR
slug: sib-fr
status: published
published_at: 2026-01-12T00:00:00Z
---
"#,
        );
        write_file(
            root,
            "content/collections/articles/fr_ca/sib-fr-ca.md",
            r#"---
id: sib-fr-ca
origin_id: deleted-origin
title: Sibling FR-CA
slug: sib-fr-ca
status: published
published_at: 2026-01-12T00:00:00Z
---
"#,
        );

        let graph = ContentGraph::build(root, multi_site_config()).await.unwrap();
        let now = Utc.with_ymd_and_hms(2026, 4, 1, 0, 0, 0).unwrap();

        // Direct lineage root assertions
        assert_eq!(
            lineage_root_id(&graph, graph.entry("cyc-a").unwrap()),
            lineage_root_id(&graph, graph.entry("cyc-b").unwrap())
        );
        assert_eq!(lineage_root_id(&graph, graph.entry("cyc-a").unwrap()), "cyc-a");
        assert_eq!(
            lineage_root_id(&graph, graph.entry("sib-fr").unwrap()),
            "deleted-origin"
        );
        assert_eq!(
            lineage_root_id(&graph, graph.entry("sib-fr-ca").unwrap()),
            "deleted-origin"
        );

        // Under `fr -> en`, cyclic `cyc-b` (fr) wins and suppresses `cyc-a` (en).
        let fr_fallback = EntryQuery::new(&graph)
            .collection("articles")
            .site("fr")
            .with_site_fallback(true)
            .as_of(now)
            .get();
        let fr_ids: Vec<&str> = fr_fallback.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(fr_ids, vec!["cyc-b", "sib-fr"]);

        // Under `fr_ca -> fr -> en`, `sib-fr-ca` wins `deleted-origin` (suppressing `sib-fr`)
        // and `cyc-b` wins the cycle (suppressing `cyc-a`).
        let fr_ca_fallback = EntryQuery::new(&graph)
            .collection("articles")
            .site("fr_ca")
            .with_site_fallback(true)
            .as_of(now)
            .get();
        let fr_ca_ids: Vec<&str> = fr_ca_fallback.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(fr_ca_ids, vec!["cyc-b", "sib-fr-ca"]);
    }
}
