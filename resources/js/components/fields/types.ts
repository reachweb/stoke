import type {
    ElementSummary,
    ResolvedFieldDef,
    TermSummary,
} from '@/types/blueprint';
import type { AssetItemDto } from '@/types/media';

export interface FieldLocalizationRenderMeta {
    /** `true` when editing a non-origin localization entry (`originId !== null`). */
    isLocalized: boolean;
    /** Short uppercase origin site code (e.g. `EN`). */
    originCode: string;
    /** Top-level field handles whose origin value changed since last translator review. */
    outdatedHandles: ReadonlySet<string>;
    /** Top-level field handles with `localizable: false` (inherited automatically from origin). */
    nonLocalizableHandles: ReadonlySet<string>;
}

export interface FieldRenderContext {
    /** Active site handle for relation searches and inline term creation. */
    site: string;
    /** Active collection handle (for `{collection}` route previews in `SlugField`). */
    collectionHandle?: string;
    /** Active collection title (for slideout breadcrumbs like `Opened from: Articles`). */
    collectionTitle?: string;
    /** Route pattern for live URI previews on `SlugField` (e.g. `/blog/{year}/{slug}`). */
    routePattern?: string | null;
    /** Structured collection ancestor path for `{parent_uri}` route previews in `SlugField`. */
    parentUri?: string | null;
    /** Active entry ID for `{id}` route previews in `SlugField`. */
    entryId?: string | null;
    /** Active entry publish timestamp (ISO 8601) for `{year}`/`{month}`/`{day}` route previews. */
    publishedAt?: string | null;
    /** Color presets sourced from `config/stoke.yaml` (eliminating hardcoded hex literals in TSX). */
    colorPresets?: string[];
    /** Multi-site localization state for inherited / localizable / outdated field chrome (`T5.8`). */
    localization?: FieldLocalizationRenderMeta | null;
    /** Pre-hydrated entry summaries keyed by ID or slug. */
    entriesByRef?: Record<string, ElementSummary>;
    /** Pre-hydrated term summaries keyed by slug or ID. */
    termsByRef?: Record<string, TermSummary>;
    /** Pre-hydrated asset metadata keyed by relative path (`T4.10`). */
    assetsByPath?: Record<string, AssetItemDto>;
    /** Registers a newly hydrated or updated entry summary in parent form state. */
    onEntrySummaryUpdated?: (summary: ElementSummary) => void;
    /** Registers a newly created/hydrated term summary in parent form state. */
    onTermSummaryUpdated?: (summary: TermSummary) => void;
    /** Registers a newly uploaded or updated asset item in parent form state. */
    onAssetSummaryUpdated?: (asset: AssetItemDto) => void;
    /** Optional callback to open an entry in a Craft 5 SlideoutDrawer. */
    onOpenEntrySlideout?: (summary: ElementSummary) => void;
}

export interface FieldComponentProps<TValue = unknown> {
    field: ResolvedFieldDef;
    /** Canonical react-hook-form dot path (e.g. `data.subtitle`, `data.seo.meta_title`). */
    name: string;
    /** DOM element ID pairing `<Label htmlFor={id}>` to the input control. */
    id: string;
    value: TValue;
    onChange: (value: TValue) => void;
    onBlur?: () => void;
    error?: string;
    disabled?: boolean;
    rootData?: Record<string, unknown>;
    localData?: Record<string, unknown>;
    context?: FieldRenderContext;
    getErrorAtPath?: (path: string) => string | undefined;
}
