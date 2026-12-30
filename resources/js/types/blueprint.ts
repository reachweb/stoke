/**
 * TypeScript mirror of Stoke CMS Blueprint, Field, Condition, Entry, and Taxonomy wire contracts.
 *
 * Strictly aligned with `crates/stoke-core/src/schema/` (`blueprint.rs`, `condition.rs`,
 * `json_schema.rs`) and `src/http/handlers/cp/{entries,taxonomies}.rs`.
 */

import type { AssetItemDto } from '@/types/media';

export type FieldType =
    | 'text'
    | 'textarea'
    | 'markdown'
    | 'aesop'
    | 'replicator'
    | 'slug'
    | 'number'
    | 'toggle'
    | 'select'
    | 'checkboxes'
    | 'date'
    | 'time'
    | 'asset'
    | 'file'
    | 'entries'
    | 'terms'
    | 'link'
    | 'code'
    | 'color'
    | 'group';

export type FieldWidth = 25 | 33 | 50 | 66 | 75 | 100;

export type ConditionExpr =
    | { equals: { field: string; value: unknown } }
    | { not_equals: { field: string; value: unknown } }
    | { truthy: { field: string } }
    | { in: { field: string; values: unknown[] } }
    | { all: { conditions: ConditionExpr[] } }
    | { any: { conditions: ConditionExpr[] } }
    | { not: ConditionExpr };

export interface ConditionContext {
    /** Entry, global, or term top-level `data` map (targeted by `"root.<path>"`). */
    root: Record<string, unknown>;
    /** Immediate enclosing scope (`root` at top level, group object inside `group`, block values inside sets). */
    local: Record<string, unknown>;
}

export type ValidationRuleDef =
    | { rule: 'required' }
    | { rule: 'accepted' }
    | { rule: 'min_length'; value: number }
    | { rule: 'max_length'; value: number }
    | { rule: 'min'; value: number }
    | { rule: 'max'; value: number }
    | { rule: 'regex'; pattern: string; message?: string | null }
    | { rule: 'email' }
    | { rule: 'phone' }
    | { rule: 'url' }
    | { rule: 'unique_in_collection' }
    | { rule: 'allowed_values'; values: string[] }
    | { rule: 'allowed_mime_types'; types: string[] }
    | { rule: 'max_items'; value: number }
    | { rule: 'min_items'; value: number };

export type PresentationKind = 'heading' | 'paragraph' | 'divider' | 'spacer';

export interface PresentationItemDef {
    presentation: PresentationKind;
    id?: string | null;
    text?: string | null;
    level?: 2 | 3 | 4 | number | null;
    width?: FieldWidth | number;
    show_when?: ConditionExpr | null;
    hide_when?: ConditionExpr | null;
}

export interface ResolvedBlockDef {
    handle: string;
    title: string;
    description?: string | null;
    icon?: string | null;
    color?: string | null;
    fields: ResolvedFieldDef[];
}

export interface ResolvedFieldDef {
    handle: string;
    display: string;
    type: FieldType;
    instructions?: string | null;
    required?: boolean;
    localizable?: boolean;
    width?: FieldWidth | number;
    isMultiple?: boolean;
    defaultValue?: unknown;
    validate?: ValidationRuleDef[];
    show_when?: ConditionExpr | null;
    hide_when?: ConditionExpr | null;
    /** Optional camelCase alias emitted by Rust DTOs (supported identically to `show_when`). */
    showWhen?: ConditionExpr | null;
    /** Optional camelCase alias emitted by Rust DTOs (supported identically to `hide_when`). */
    hideWhen?: ConditionExpr | null;
    config?: Record<string, unknown>;
    /** Nested child field definitions for `type: 'group'`. */
    fields?: ResolvedFieldDef[];
    /** Allowed reusable block schemas for `type: 'aesop'` (`sets`) and `type: 'replicator'` (`blocks`). */
    blocks?: ResolvedBlockDef[];
}

export interface BlueprintSectionDef {
    key: string;
    display: string;
    placement: 'main' | 'sidebar';
    fields: ResolvedFieldDef[];
}

export interface ResolvedBlueprintDef {
    key: string;
    handle: string;
    namespace: string;
    title: string;
    description?: string | null;
    icon?: string | null;
    color?: string | null;
    sections: BlueprintSectionDef[];
}

export type LinkFieldValue =
    | { kind: 'url'; url: string; label?: string | null; new_tab?: boolean | null }
    | { kind: 'entry'; entry_id: string; label?: string | null; new_tab?: boolean | null }
    | { kind: 'email'; email: string; label?: string | null; new_tab?: boolean | null };

export interface EntryBacklink {
    entryId: string;
    title: string;
    collection: string;
    collectionTitle: string;
    field: string;
    url: string;
}

export interface ElementSummary {
    id: string;
    title: string;
    subtitle?: string | null;
    slug: string;
    collection: string;
    collectionTitle: string;
    blueprint: string;
    blueprintTitle: string;
    blueprintIcon?: string | null;
    blueprintColor?: string | null;
    status: string;
    uri?: string | null;
    excerpt?: string | null;
    avatarUrl?: string | null;
    initials: string;
    editUrl: string;
    jsonUrl: string;
}

export interface TermSummary {
    id: string;
    slug: string;
    title: string;
    taxonomy: string;
    taxonomyTitle: string;
    entryCount: number;
}

export interface CollectionBlueprintOption {
    key: string;
    handle: string;
    title: string;
    icon?: string | null;
    color?: string | null;
}

export interface CollectionSiteOption {
    handle: string;
    name: string;
    locale: string;
    code: string;
}

export interface CollectionPermissions {
    canCreate: boolean;
    canEdit: boolean;
    canPublish: boolean;
    canDelete: boolean;
}

export interface CollectionMeta {
    handle: string;
    title: string;
    singularTitle: string;
    route?: string | null;
    dated: boolean;
    structured: boolean;
    sortField?: string | null;
    sortDir: 'asc' | 'desc';
    contentDir: string;
    createUrl: string;
    indexUrl: string;
    bulkUrl: string;
    treeUrl?: string | null;
    blueprints: CollectionBlueprintOption[];
    sites: CollectionSiteOption[];
    permissions: CollectionPermissions;
}

export interface CollectionEntryRow {
    id: string;
    title: string;
    slug: string;
    uri?: string | null;
    blueprint: string;
    blueprintTitle: string;
    status: string;
    origin: 'mcp' | 'manual' | 'imported' | string;
    originLabel: string;
    authorName: string;
    authorInitials: string;
    updatedAt: string;
    updatedLabel: string;
    updatedRelative: string;
    publishedAt?: string | null;
    sourcePath: string;
    etag: string;
    editUrl: string;
    backlinks: EntryBacklink[];
}

export interface PaginatedEntries {
    items: CollectionEntryRow[];
    total: number;
    page: number;
    perPage: number;
    totalPages: number;
    hasPrev: boolean;
    hasNext: boolean;
}

export interface CollectionFilters {
    q: string;
    status: string;
    blueprint: string;
    site: string;
    sort: string;
    dir: 'asc' | 'desc';
    page: number;
    perPage: number;
}

export interface TermCollectionUsage {
    handle: string;
    title: string;
    count: number;
}

export interface TaxonomyTermRow {
    id: string;
    slug: string;
    title: string;
    uri?: string | null;
    entryCount: number;
    unused: boolean;
    usedIn: TermCollectionUsage[];
    updatedAt: string;
    updatedLabel: string;
    updatedRelative: string;
    sourcePath: string;
    /** JSON GET/PUT endpoint for the term slideout (includes `?site=`). */
    editUrl: string;
}

export interface PaginatedTerms {
    items: TaxonomyTermRow[];
    total: number;
    page: number;
    perPage: number;
    totalPages: number;
    hasPrev: boolean;
    hasNext: boolean;
}

export interface TaxonomyFilters {
    q: string;
    collection: string;
    usage: 'all' | 'used' | 'unused' | string;
    site: string;
    sort: string;
    dir: 'asc' | 'desc';
    page: number;
    perPage: number;
}

export interface TaxonomyCollectionOption {
    handle: string;
    title: string;
}

export interface TaxonomyMeta {
    handle: string;
    title: string;
    singularTitle: string;
    route?: string | null;
    usedBySummary: string;
    collections: TaxonomyCollectionOption[];
    indexUrl: string;
    createTermUrl: string;
    canManage: boolean;
    /** May change settings or delete the taxonomy. */
    canConfigure: boolean;
    updateUrl: string;
    bulkUrl: string;
    /** `null` when no Blueprint exists for this taxonomy's terms. */
    blueprintUrl: string | null;
    etag: string | null;
    /** Collection handles that list this taxonomy in `collection.yaml`. */
    linkedCollections: string[];
    deletable: boolean;
    deleteBlockers: TaxonomyDeleteBlockers;
}

export interface TaxonomyDeleteBlockers {
    entryCount: number;
    fields: Array<{ blueprintKey: string; fieldHandle: string }>;
    globals: TermHolder[];
}

/**
 * Something other than an entry that uses terms: a global set, another term, or a Blueprint field's
 * default. The server sends all three in its `globals` lists.
 */
export interface TermHolder {
    kind: 'global' | 'term' | 'default';
    handle: string;
    title: string;
    /** Empty for defaults. */
    site: string;
    termSlugs: string[];
    editUrl: string;
}

/** The original entry a localized entry inherits a term from. */
export interface TermOrigin {
    entryId: string;
    title: string;
    editUrl: string;
}

/** Row of the Taxonomies index (`GET /cp/taxonomies`). */
export interface TaxonomyListRow {
    handle: string;
    title: string;
    sourcePath: string;
    /** Explicit route; `null` means terms are served at `/{handle}/{slug}`. */
    route: string | null;
    termCount: number;
    entryCount: number;
    collections: TaxonomyCollectionOption[];
    blueprintHandle: string;
    updatedAt?: string | null;
    updatedLabel: string;
    indexUrl: string;
    canManage: boolean;
    canConfigure: boolean;
}

export interface TermUsageEntry {
    entryId: string;
    title: string;
    collection: string;
    collectionTitle: string;
    status: string;
    editUrl: string;
    inheritedFrom: TermOrigin | null;
}

/** Entry reported by the term delete guard (`409 backlinks_exist`). */
export interface TermBacklink {
    entryId: string;
    title: string;
    collection: string;
    collectionTitle: string;
    editUrl: string;
    termSlugs: string[];
    inheritedFrom: TermOrigin | null;
}

/** Term slideout payload (`GET /cp/taxonomies/{handle}/terms/{slug}`). */
export interface TermEditorPayload {
    term: {
        id: string;
        slug: string;
        title: string;
        taxonomy: string;
        site: string;
        uri: string | null;
        sourcePath: string;
        etag: string | null;
        data: Record<string, unknown>;
        entryCount: number;
        /** Locked while an entry or a `TermHolder` uses the term. */
        slugLocked: boolean;
        updatedLabel: string;
    };
    taxonomy: { handle: string; title: string; singularTitle: string; route: string | null };
    blueprint: ResolvedBlueprintDef;
    jsonSchema: Record<string, unknown>;
    hydratedRelations: HydratedRelations;
    /** At most 20 entries; `usedByCollections` carries the full counts. */
    usedBy: TermUsageEntry[];
    usedByCollections: TermCollectionUsage[];
    usedByGlobals: TermHolder[];
    canManage: boolean;
    updateUrl: string;
}

export interface EntryLocale {
    site: string;
    locale: string;
    code: string;
    name: string;
    isOrigin: boolean;
    isCurrent: boolean;
    status?: string | null;
    entryId?: string | null;
    editUrl?: string | null;
    outdatedCount?: number;
}

export interface EntryScheduleInfo {
    scheduleNonce: string;
    scheduledAt: string;
    scheduledLabel: string;
    workflowRunId?: string | null;
}

export interface EditorialReviewSummary {
    id: number;
    status: string;
    workflowRunId?: string | null;
    authorId?: number | null;
    authorName: string;
    authorInitials: string;
    reviewerId?: number | null;
    reviewerName?: string | null;
    reviewerInitials?: string | null;
    note?: string | null;
    feedback?: string | null;
    createdAt: string;
    createdRelative: string;
    decidedAt?: string | null;
    isCurrentUserReviewer: boolean;
    canDecide: boolean;
    baseEtag?: string | null;
    baseRevisionId?: number | null;
    sinceLabel?: string | null;
}

export interface ReviewerOption {
    id: number;
    name: string;
    email: string;
    initials: string;
    role: string;
}

export interface OutdatedFieldDiff {
    handle: string;
    label: string;
    fieldType: string;
    originPrevious: unknown;
    originCurrent: unknown;
    originUpdatedAt: string;
    originUpdatedRelative: string;
    originUpdatedBy?: string | null;
}

export interface EntryLocalizationMeta {
    isLocalized: boolean;
    originEntryId?: string | null;
    originSite?: string | null;
    originCode?: string | null;
    originName?: string | null;
    originEditUrl?: string | null;
    originUpdatedAt?: string | null;
    originUpdatedRelative?: string | null;
    originUpdatedBy?: string | null;
    nonLocalizableFields: string[];
    outdatedFields: OutdatedFieldDiff[];
}

export interface EntryEditorData {
    id?: string | null;
    collection: string;
    blueprint: string;
    site: string;
    originId?: string | null;
    slug: string;
    uri?: string | null;
    parentUri?: string | null;
    status: string;
    publishedAt?: string | null;
    updatedAt?: string | null;
    updatedLabel?: string | null;
    updatedBy?: string | null;
    sourcePath: string;
    etag?: string | null;
    data: Record<string, unknown>;
    bodyMarkdown: string;
    backlinks: EntryBacklink[];
}

export interface HydratedRelations {
    entries: Record<string, ElementSummary>;
    terms: Record<string, TermSummary>;
    assets?: Record<string, AssetItemDto>;
}

export interface ProvisionalAutosave {
    id: number;
    entryId: string;
    baseEtag?: string | null;
    contentHash: string;
    updatedAt: string;
    updatedRelative: string;
    slug: string;
    status: string;
    publishedAt?: string | null;
    blueprint?: string | null;
    data: Record<string, unknown>;
    bodyMarkdown: string;
}

export interface EntryEditorPayload {
    mode: 'create' | 'edit';
    collection: CollectionMeta;
    blueprint: ResolvedBlueprintDef;
    jsonSchema: Record<string, unknown>;
    entry: EntryEditorData;
    locales: EntryLocale[];
    hydratedRelations: HydratedRelations;
    colorPresets: string[];
    submitUrl: string;
    deleteUrl?: string | null;
    revisionCount?: number;
    provisionalAutosave?: ProvisionalAutosave | null;
    activeSchedule?: EntryScheduleInfo | null;
    activeReview?: EditorialReviewSummary | null;
    latestFeedbackReview?: EditorialReviewSummary | null;
    reviewers?: ReviewerOption[];
    localization?: EntryLocalizationMeta | null;
}

export interface EntryFormValues {
    slug: string;
    status: string;
    publishedAt: string | null;
    blueprint: string;
    site: string;
    originId: string | null;
    data: Record<string, unknown>;
    bodyMarkdown: string;
}

/**
 * Flattened modular block matching Rust `ReplicatorBlock` (`#[serde(flatten)]`).
 * Block field values sit at the top level alongside `id`, `type`, and `enabled` —
 * distinct from `AesopNode::Set`, which nests values inside `values: { ... }`.
 */
export interface ReplicatorBlockValue {
    id: string;
    type: string;
    enabled: boolean;
    [fieldHandle: string]: unknown;
}

export interface NavItemDto {
    id?: string | null;
    title: string;
    entryId?: string | null;
    url?: string | null;
    target?: string | null;
    resolvedPath: string;
    isExternal: boolean;
    visible: boolean;
    data: Record<string, unknown>;
    children: NavItemDto[];
}

export interface NavSummaryDto {
    handle: string;
    title: string;
    itemCount: number;
    editUrl: string;
}

export interface NavigationEditPayload {
    navigation: {
        handle: string;
        title: string;
        site: string;
        maxDepth: number;
        sourcePath: string;
        fileName: string;
        etag: string;
        itemCount: number;
        updatedLabel?: string | null;
        saveUrl: string;
    };
    tree: NavItemDto[];
    hydratedEntries: Record<string, ElementSummary>;
    navigations: NavSummaryDto[];
    canEdit: boolean;
}

export interface CollectionTreeNodeDto {
    entryId: string;
    title: string;
    slug: string;
    uri: string;
    status: string;
    blueprintTitle: string;
    updatedLabel: string;
    updatedRelative: string;
    editUrl: string;
    isOrphan?: boolean;
    children: CollectionTreeNodeDto[];
}

export interface CollectionTreePayload {
    collection: CollectionMeta;
    site: string;
    siteDomain: string;
    routePattern: string;
    maxDepth: number;
    totalPages: number;
    etag?: string | null;
    saveUrl: string;
    tree: CollectionTreeNodeDto[];
}
