/**
 * Visual Click-to-Edit target resolution, geometry placement, and block quick-action helpers
 * for Stoke's Split-Screen Live Preview (v0.2, Paraframe `frame:br0qt008pt`, `frame:2w7gt43uej`,
 * `frame:kbaanixo7t`).
 */

import type { AesopNode } from '@/lib/aesopCodec';
import type {
    FieldType,
    ReplicatorBlockValue,
    ResolvedBlockDef,
    ResolvedBlueprintDef,
    ResolvedFieldDef,
} from '@/types/blueprint';

export type PreviewSelectionOrigin = 'preview' | 'editor';

export interface PreviewReferencedEntry {
    id: string;
    collection: string;
    collectionTitle: string;
    blueprintTitle: string;
    title: string;
    site: string;
    status: string;
    uri?: string | null;
    localUri?: string | null;
    publicUrl?: string | null;
    editUrl: string;
    jsonUrl: string;
    canEdit: boolean;
}

export type PreviewTarget =
    | {
          kind: 'field';
          /** Field path from `data-stoke-field` (e.g. `title`, `author`, `seo.meta_title`, `slug`). */
          fieldPath: string;
          /** Optional display label override from `data-stoke-label`. */
          labelOverride?: string | null;
      }
    | {
          kind: 'block';
          /** Block ID from `data-stoke-block` (ULID or handle fallback). */
          blockId: string;
          /** Block type handle from `data-stoke-block-type`. */
          blockType?: string | null;
          /** Owning Blueprint field path from `data-stoke-block-field`. */
          blockField?: string | null;
      }
    | {
          kind: 'entry';
          /** Referenced entry ID (from `data-stoke-entry` or URI match against `referencedEntries`). */
          entryId: string;
          /** Owning collection handle (from `data-stoke-entry-collection` or `referencedEntries`). */
          collection?: string | null;
          /** Optional display label override from `data-stoke-label`. */
          labelOverride?: string | null;
      };

export interface ResolvedPreviewField {
    /** Canonical RHF `data-field-path` value (e.g. `data.title`, `data.author`, `slug`, `publishedAt`, `bodyMarkdown`). */
    rhfPath: string;
    /** Template marker handle shown in the mono pill chip (e.g. `title`, `author`, `seo.meta_title`). */
    handle: string;
    /** Human-readable Blueprint display label (e.g. `Title`, `Author`, `Publish date`). */
    label: string;
    /** Blueprint or inferred field type (drives pill icon selection). */
    fieldType: FieldType | 'status';
    /** Where the field lives in the Entry Editor. */
    placement: 'main' | 'sidebar' | 'inspector';
    /** Section tab key when `placement === 'main'`. */
    sectionKey: string | null;
}

export interface ResolvedPreviewBlock {
    /** Canonical block ID (`block.id` or `set.id`). */
    blockId: string;
    /** Block type handle (e.g. `callout`, `hero`). */
    blockType: string;
    /** Human-readable block title from Blueprint schema (e.g. `Callout`). */
    blockTitle: string;
    /** Optional Lucide icon key from Blueprint block schema. */
    blockIcon?: string | null;
    /** Owning field storage kind. */
    kind: 'replicator' | 'aesop';
    /** Owning field handle or dot-path under `data` (e.g. `blocks`, `body`, `landing.blocks`). */
    fieldPath: string;
    /** Canonical RHF dot-path (e.g. `data.blocks`, `data.body`). */
    rhfFieldPath: string;
    /** Section placement of the owning field. */
    placement: 'main' | 'sidebar';
    /** Section tab key hosting the owning field. */
    sectionKey: string | null;
    /** 0-based index within the owning array (`ReplicatorBlock[]` or `AesopNode[]`). */
    index: number;
    /** Total items in the owning array. */
    total: number;
    /** Whether the block is currently enabled. */
    enabled: boolean;
    /** Whether the block can move up one position. */
    canMoveUp: boolean;
    /** Whether the block can move down one position. */
    canMoveDown: boolean;
}

export type BlockQuickAction = 'move-up' | 'move-down' | 'hide';

export interface SimpleRect {
    left: number;
    top: number;
    width: number;
    height: number;
}

export interface ComputedOverlayGeometry {
    visible: boolean;
    box: SimpleRect;
    pill: {
        left: number;
        top: number;
        side: 'top' | 'bottom';
    };
}

export function previewTargetsEqual(a: PreviewTarget | null, b: PreviewTarget | null): boolean {
    if (a === b) return true;
    if (!a || !b || a.kind !== b.kind) return false;
    if (a.kind === 'field' && b.kind === 'field') {
        return normalizeTemplateFieldPath(a.fieldPath) === normalizeTemplateFieldPath(b.fieldPath);
    }
    if (a.kind === 'block' && b.kind === 'block') {
        return a.blockId === b.blockId;
    }
    if (a.kind === 'entry' && b.kind === 'entry') {
        return a.entryId === b.entryId;
    }
    return false;
}

/**
 * Normalizes a URL path for click-through entry matching: decodes percent-encoded UTF-8
 * segments, ensures a leading `/`, strips trailing slashes (except for `/`), and drops any
 * query/hash suffixes.
 */
export function normalizePreviewPathname(rawPath: string): string {
    const trimmed = rawPath.trim();
    if (!trimmed) return '';
    const withoutQuery = trimmed.split(/[?#]/, 1)[0] ?? '';
    if (!withoutQuery) return '';
    let decoded = withoutQuery;
    try {
        decoded = decodeURIComponent(withoutQuery);
    } catch {
        // Keep malformed percent sequences untouched rather than throwing.
    }
    const withLeading = decoded.startsWith('/') ? decoded : `/${decoded}`;
    const collapsed = withLeading.replace(/\/{2,}/g, '/');
    return collapsed.length > 1 ? collapsed.replace(/\/+$/, '') : collapsed;
}

export interface IndexedReferencedEntry {
    entry: PreviewReferencedEntry;
    publicOrigin: string | null;
}

export interface ReferencedEntryIndex {
    readonly size: number;
    readonly byId: ReadonlyMap<string, PreviewReferencedEntry>;
    readonly byPublicPath: ReadonlyMap<string, readonly IndexedReferencedEntry[]>;
    readonly byLocalPath: ReadonlyMap<string, readonly IndexedReferencedEntry[]>;
}

function parseOriginSafe(rawUrl: string | null | undefined): string | null {
    if (!rawUrl) return null;
    try {
        return new URL(rawUrl).origin;
    } catch {
        return null;
    }
}

/**
 * Builds an O(1) lookup index over `referencedEntries` so Live Preview hover/click and marker
 * scans avoid O(anchors × entries) loops and repeated `new URL()` allocations.
 */
export function buildReferencedEntryIndex(
    entries: readonly PreviewReferencedEntry[],
): ReferencedEntryIndex {
    const byId = new Map<string, PreviewReferencedEntry>();
    const byPublicPath = new Map<string, IndexedReferencedEntry[]>();
    const byLocalPath = new Map<string, IndexedReferencedEntry[]>();

    for (const entry of entries) {
        byId.set(entry.id, entry);
        const indexed: IndexedReferencedEntry = {
            entry,
            publicOrigin: parseOriginSafe(entry.publicUrl),
        };
        if (entry.uri) {
            const path = normalizePreviewPathname(entry.uri);
            if (path) {
                const bucket = byPublicPath.get(path);
                if (bucket) bucket.push(indexed);
                else byPublicPath.set(path, [indexed]);
            }
        } else if (entry.localUri) {
            const path = normalizePreviewPathname(entry.localUri);
            if (path) {
                const bucket = byLocalPath.get(path);
                if (bucket) bucket.push(indexed);
                else byLocalPath.set(path, [indexed]);
            }
        }
    }

    return { size: entries.length, byId, byPublicPath, byLocalPath };
}

function isReferencedEntryIndex(
    value: readonly PreviewReferencedEntry[] | ReferencedEntryIndex,
): value is ReferencedEntryIndex {
    return !Array.isArray(value);
}

/**
 * Matches an anchor `href` inside the Live Preview iframe against the server-verified
 * `referencedEntries` collected from `collection()`, `entry_by_id()`, `entries` relations, and
 * entry `link` fields.
 *
 * Rejects non-HTTP(S) schemes (`mailto:`, `tel:`, `javascript:`), hash-only links (`#...`),
 * query-only links (`?page=2`), bare relative paths (`chess`), and external origins that match
 * neither the preview iframe origin nor the entry's configured `publicUrl`.
 */
export function matchHrefToReferencedEntry(
    rawHref: string | null | undefined,
    iframeOrigin: string,
    entriesOrIndex: readonly PreviewReferencedEntry[] | ReferencedEntryIndex,
): PreviewReferencedEntry | null {
    const index = isReferencedEntryIndex(entriesOrIndex)
        ? entriesOrIndex
        : buildReferencedEntryIndex(entriesOrIndex);
    if (!rawHref || index.size === 0) return null;
    const trimmed = rawHref.trim();
    if (!trimmed || trimmed.startsWith('#') || trimmed.startsWith('?')) return null;

    const lower = trimmed.toLowerCase();
    const isSlashPrefixed = trimmed.startsWith('/');
    const isExplicitHttp = lower.startsWith('http://') || lower.startsWith('https://');
    if (!isSlashPrefixed && !isExplicitHttp) {
        return null;
    }

    const fallbackOrigin = iframeOrigin && iframeOrigin !== 'null' ? iframeOrigin : 'http://localhost';
    const isRootRelative = isSlashPrefixed && !trimmed.startsWith('//');

    let parsedUrl: URL;
    try {
        parsedUrl = new URL(trimmed, fallbackOrigin);
    } catch {
        return null;
    }

    if (parsedUrl.protocol !== 'http:' && parsedUrl.protocol !== 'https:') {
        return null;
    }

    const targetPath = normalizePreviewPathname(parsedUrl.pathname);
    if (!targetPath) return null;

    const originMatchesCandidate = (candidate: IndexedReferencedEntry): boolean => {
        if (isRootRelative || parsedUrl.origin === fallbackOrigin) {
            return true;
        }
        return candidate.publicOrigin !== null && candidate.publicOrigin === parsedUrl.origin;
    };

    // Pass 1: exact public `uri` match (e.g. `/en/games/chess`, `/articles/welcome`).
    const publicMatches = index.byPublicPath.get(targetPath);
    if (publicMatches) {
        for (const candidate of publicMatches) {
            if (originMatchesCandidate(candidate)) {
                return candidate.entry;
            }
        }
    }

    // Pass 2: fallback to `localUri` only when `uri` is absent.
    const localMatches = index.byLocalPath.get(targetPath);
    if (localMatches) {
        for (const candidate of localMatches) {
            if (originMatchesCandidate(candidate)) {
                return candidate.entry;
            }
        }
    }

    return null;
}

/**
 * Strips leading `entry.` or `data.` prefixes so `data-stoke-field="entry.title"` and
 * `data-stoke-field="title"` normalize consistently.
 */
export function normalizeTemplateFieldPath(rawPath: string): string {
    const trimmed = rawPath.trim();
    if (trimmed.startsWith('entry.')) {
        return trimmed.slice('entry.'.length);
    }
    if (trimmed.startsWith('data.')) {
        return trimmed.slice('data.'.length);
    }
    return trimmed;
}

export function humanizeHandle(handle: string): string {
    const leaf = handle.split('.').pop() ?? handle;
    const words = leaf
        .replace(/([a-z0-9])([A-Z])/g, '$1 $2')
        .replace(/[_-]+/g, ' ')
        .trim()
        .split(/\s+/)
        .filter(Boolean);
    if (words.length === 0) return handle;
    return words.map((w) => w.charAt(0).toUpperCase() + w.slice(1).toLowerCase()).join(' ');
}

function findNestedFieldDef(
    fields: readonly ResolvedFieldDef[],
    segments: readonly string[],
): ResolvedFieldDef | null {
    if (segments.length === 0) return null;
    const [head, ...rest] = segments;
    const match = fields.find((f) => f.handle === head);
    if (!match) return null;
    if (rest.length === 0) return match;
    if (match.fields && match.fields.length > 0) {
        return findNestedFieldDef(match.fields, rest);
    }
    return match;
}

/**
 * Resolves a `data-stoke-field` attribute path against the active Blueprint and Stoke system
 * fields (`slug`, `status`, `published_at`, `body`).
 */
export function resolveFieldTarget(
    blueprint: ResolvedBlueprintDef,
    rawFieldPath: string,
    labelOverride?: string | null,
): ResolvedPreviewField {
    const normalized = normalizeTemplateFieldPath(rawFieldPath);
    const cleanOverride = labelOverride?.trim() || null;

    if (normalized === 'slug') {
        return {
            rhfPath: 'slug',
            handle: 'slug',
            label: cleanOverride ?? 'Slug',
            fieldType: 'slug',
            placement: 'inspector',
            sectionKey: null,
        };
    }
    if (normalized === 'status') {
        return {
            rhfPath: 'status',
            handle: 'status',
            label: cleanOverride ?? 'Status',
            fieldType: 'status',
            placement: 'inspector',
            sectionKey: null,
        };
    }
    if (normalized === 'published_at' || normalized === 'publishedAt') {
        return {
            rhfPath: 'publishedAt',
            handle: 'published_at',
            label: cleanOverride ?? 'Publish date',
            fieldType: 'date',
            placement: 'inspector',
            sectionKey: null,
        };
    }

    const segments = normalized.split('.').filter(Boolean);
    for (const section of blueprint.sections) {
        const matched = findNestedFieldDef(section.fields, segments);
        if (matched) {
            return {
                rhfPath: `data.${segments.join('.')}`,
                handle: segments.join('.'),
                label: cleanOverride ?? matched.display ?? humanizeHandle(normalized),
                fieldType: matched.type,
                placement: section.placement,
                sectionKey: section.key,
            };
        }
    }

    // Fallback for document-level flat-file Markdown body (`entry.body_html` / `bodyMarkdown`).
    if (
        normalized === 'body' ||
        normalized === 'body_markdown' ||
        normalized === 'bodyMarkdown' ||
        normalized === 'body_html'
    ) {
        const primaryMain = blueprint.sections.find((s) => s.placement === 'main');
        return {
            rhfPath: 'bodyMarkdown',
            handle: normalized === 'body_html' ? 'body' : normalized,
            label: cleanOverride ?? 'Body',
            fieldType: 'markdown',
            placement: 'main',
            sectionKey: primaryMain?.key ?? null,
        };
    }

    const primaryMain = blueprint.sections.find((s) => s.placement === 'main');
    return {
        rhfPath: `data.${normalized}`,
        handle: normalized,
        label: cleanOverride ?? humanizeHandle(normalized),
        fieldType: 'text',
        placement: 'main',
        sectionKey: primaryMain?.key ?? null,
    };
}

/**
 * Converts an editor `data-field-path` (e.g. `data.author`, `publishedAt`, `bodyMarkdown`, `slug`)
 * into a template `data-stoke-field` path for Editor -> Preview focus sync.
 */
export function rhfPathToTemplateFieldPath(rhfPath: string): string {
    if (rhfPath === 'publishedAt') return 'published_at';
    if (rhfPath === 'bodyMarkdown') return 'body';
    if (rhfPath.startsWith('data.')) {
        return rhfPath.slice('data.'.length);
    }
    return rhfPath;
}

/**
 * Returns candidate `data-stoke-field` attribute values in a preview iframe that correspond to
 * a canonical template field path (e.g. `published_at` also matches `publishedAt`, `body` also
 * matches `body_markdown` / `body_html`).
 */
export function templateFieldPathCandidates(fieldPath: string): string[] {
    const normalized = normalizeTemplateFieldPath(fieldPath);
    const out = new Set<string>([normalized, `entry.${normalized}`, `data.${normalized}`]);
    if (normalized === 'published_at' || normalized === 'publishedAt') {
        out.add('published_at');
        out.add('publishedAt');
    }
    if (
        normalized === 'body' ||
        normalized === 'body_markdown' ||
        normalized === 'bodyMarkdown' ||
        normalized === 'body_html'
    ) {
        out.add('body');
        out.add('body_markdown');
        out.add('bodyMarkdown');
        out.add('body_html');
    }
    return Array.from(out);
}

interface BlockFieldDescriptor {
    kind: 'replicator' | 'aesop';
    fieldPath: string;
    placement: 'main' | 'sidebar';
    sectionKey: string;
    blocks: readonly ResolvedBlockDef[];
}

function collectBlockFieldsFromDefs(
    fields: readonly ResolvedFieldDef[],
    prefix: string,
    placement: 'main' | 'sidebar',
    sectionKey: string,
    out: BlockFieldDescriptor[],
): void {
    for (const field of fields) {
        const path = prefix ? `${prefix}.${field.handle}` : field.handle;
        if (field.type === 'replicator' || field.type === 'aesop') {
            out.push({
                kind: field.type,
                fieldPath: path,
                placement,
                sectionKey,
                blocks: field.blocks ?? [],
            });
        } else if (field.type === 'group' && field.fields) {
            collectBlockFieldsFromDefs(field.fields, path, placement, sectionKey, out);
        }
    }
}

function getValueAtDotPath(root: Record<string, unknown>, dotPath: string): unknown {
    const parts = dotPath.split('.').filter(Boolean);
    let cursor: unknown = root;
    for (const part of parts) {
        if (!cursor || typeof cursor !== 'object' || Array.isArray(cursor)) {
            return undefined;
        }
        cursor = (cursor as Record<string, unknown>)[part];
    }
    return cursor;
}

function isAesopSetNode(node: unknown): node is Extract<AesopNode, { kind: 'set' }> {
    return (
        Boolean(node) &&
        typeof node === 'object' &&
        !Array.isArray(node) &&
        (node as { kind?: unknown }).kind === 'set'
    );
}

function isReplicatorBlockItem(node: unknown): node is ReplicatorBlockValue {
    return (
        Boolean(node) &&
        typeof node === 'object' &&
        !Array.isArray(node) &&
        typeof (node as { id?: unknown }).id === 'string' &&
        typeof (node as { type?: unknown }).type === 'string'
    );
}

/**
 * Resolves a `data-stoke-block` ID across all Replicator and Aesop fields in the Blueprint &
 * current form `data`, computing move/hide capabilities and Blueprint block schema metadata.
 */
export function resolveBlockTarget(
    blueprint: ResolvedBlueprintDef,
    data: Record<string, unknown>,
    blockId: string,
    blockTypeHint?: string | null,
    blockFieldHint?: string | null,
): ResolvedPreviewBlock | null {
    const descriptors: BlockFieldDescriptor[] = [];
    for (const section of blueprint.sections) {
        collectBlockFieldsFromDefs(
            section.fields,
            '',
            section.placement,
            section.key,
            descriptors,
        );
    }

    // Prioritize descriptor matching `blockFieldHint` (from `data-stoke-block-field`) first.
    const cleanFieldHint = blockFieldHint ? normalizeTemplateFieldPath(blockFieldHint) : null;
    const ordered = cleanFieldHint
        ? [
              ...descriptors.filter((d) => d.fieldPath === cleanFieldHint),
              ...descriptors.filter((d) => d.fieldPath !== cleanFieldHint),
          ]
        : descriptors;

    const searchByPredicate = (
        matchReplicator: (blk: ReplicatorBlockValue) => boolean,
        matchAesop: (node: Extract<AesopNode, { kind: 'set' }>) => boolean,
    ): ResolvedPreviewBlock | null => {
        for (const desc of ordered) {
            const rawVal = getValueAtDotPath(data, desc.fieldPath);
            if (!Array.isArray(rawVal)) continue;

            if (desc.kind === 'replicator') {
                const idx = rawVal.findIndex(
                    (item) => isReplicatorBlockItem(item) && matchReplicator(item),
                );
                if (idx >= 0) {
                    const item = rawVal[idx] as ReplicatorBlockValue;
                    const schema = desc.blocks.find((b) => b.handle === item.type);
                    return {
                        blockId: item.id,
                        blockType: item.type,
                        blockTitle: schema?.title ?? humanizeHandle(item.type),
                        blockIcon: schema?.icon ?? null,
                        kind: 'replicator',
                        fieldPath: desc.fieldPath,
                        rhfFieldPath: `data.${desc.fieldPath}`,
                        placement: desc.placement,
                        sectionKey: desc.sectionKey,
                        index: idx,
                        total: rawVal.length,
                        enabled: item.enabled !== false,
                        canMoveUp: idx > 0,
                        canMoveDown: idx < rawVal.length - 1,
                    };
                }
            } else {
                const idx = rawVal.findIndex(
                    (item) => isAesopSetNode(item) && matchAesop(item),
                );
                if (idx >= 0) {
                    const item = rawVal[idx] as Extract<AesopNode, { kind: 'set' }>;
                    const schema = desc.blocks.find((b) => b.handle === item.type);
                    return {
                        blockId: item.id,
                        blockType: item.type,
                        blockTitle: schema?.title ?? humanizeHandle(item.type),
                        blockIcon: schema?.icon ?? null,
                        kind: 'aesop',
                        fieldPath: desc.fieldPath,
                        rhfFieldPath: `data.${desc.fieldPath}`,
                        placement: desc.placement,
                        sectionKey: desc.sectionKey,
                        index: idx,
                        total: rawVal.length,
                        enabled: item.enabled !== false,
                        canMoveUp: idx > 0,
                        canMoveDown: idx < rawVal.length - 1,
                    };
                }
            }
        }
        return null;
    };

    // 1. Exact ID match (primary contract from `render_blocks()` / `stoke_block()`).
    const exact = searchByPredicate(
        (blk) => blk.id === blockId,
        (setNode) => setNode.id === blockId,
    );
    if (exact) return exact;

    // 2. Graceful fallback if an author manually wrote `data-stoke-block="callout"` (type instead of ID).
    const fallbackType = (blockTypeHint || blockId).trim();
    if (fallbackType) {
        const byType = searchByPredicate(
            (blk) => blk.type === fallbackType && blk.enabled !== false,
            (setNode) => setNode.type === fallbackType && setNode.enabled !== false,
        );
        if (byType) return byType;
    }

    return null;
}

/**
 * Pure helper applying a Replicator or Aesop block quick action (`move-up`, `move-down`, `hide`)
 * to a cloned array value, returning `null` if the action is a no-op or out of bounds.
 */
export function applyBlockActionToList<T extends { id?: string; enabled?: boolean }>(
    list: readonly T[],
    index: number,
    action: BlockQuickAction,
): T[] | null {
    if (index < 0 || index >= list.length) return null;

    if (action === 'move-up') {
        if (index <= 0) return null;
        const next = [...list];
        const [moved] = next.splice(index, 1);
        next.splice(index - 1, 0, moved);
        return next;
    }

    if (action === 'move-down') {
        if (index >= list.length - 1) return null;
        const next = [...list];
        const [moved] = next.splice(index, 1);
        next.splice(index + 1, 0, moved);
        return next;
    }

    // `hide` -> set `enabled: false` (non-destructive; stays editable in the left editor).
    const next = list.map((item, idx) =>
        idx === index ? { ...item, enabled: false } : item,
    );
    return next;
}

export interface OverlayGeometryInput {
    targetRect: SimpleRect;
    viewportWidth: number;
    viewportHeight: number;
    /** Whether the target is a block/padded box (no extra padding) vs bare text/inline element. */
    isBoxElement: boolean;
    /** Pill height in px (default `24`). */
    pillHeight?: number;
    /** Estimated or measured pill width in px (default `168`). */
    pillWidth?: number;
    /** Vertical gap between outline box and pill (default `0` for selected blocks, `4` for fields). */
    pillGap?: number;
    /** Left indent offset of pill relative to outline box (default `8` for selected, `0` for hover). */
    pillIndent?: number;
    /** Bounding rects of nearby content elements above/below that a pill should avoid covering. */
    obstacleRects?: readonly SimpleRect[];
}

function rectsOverlap(a: SimpleRect, b: SimpleRect): boolean {
    if (a.width <= 0 || a.height <= 0 || b.width <= 0 || b.height <= 0) {
        return false;
    }
    return (
        a.left < b.left + b.width &&
        a.left + a.width > b.left &&
        a.top < b.top + b.height &&
        a.top + a.height > b.top
    );
}

/**
 * Pure geometry solver computing the outline box and smart floating pill placement:
 * - Docks top-left by default.
 * - Automatically flips **below** when top placement would clip above the iframe viewport OR
 *   overlap an adjacent text/heading element immediately above (as seen on `Author author` in
 *   Paraframe `frame:2w7gt43uej`).
 * - Clamps horizontally within `[4, viewportWidth - pillWidth - 4]`.
 */
export function computeOverlayGeometry({
    targetRect,
    viewportWidth,
    viewportHeight,
    isBoxElement,
    pillHeight = 24,
    pillWidth = 168,
    pillGap = 4,
    pillIndent = 0,
    obstacleRects = [],
}: OverlayGeometryInput): ComputedOverlayGeometry {
    const isEmpty = targetRect.width <= 0 && targetRect.height <= 0;
    const isOffscreen =
        targetRect.top + targetRect.height <= 0 ||
        targetRect.top >= viewportHeight ||
        targetRect.left + targetRect.width <= 0 ||
        targetRect.left >= viewportWidth;

    if (isEmpty || isOffscreen || viewportWidth <= 0 || viewportHeight <= 0) {
        return {
            visible: false,
            box: { left: 0, top: 0, width: 0, height: 0 },
            pill: { left: 0, top: 0, side: 'top' },
        };
    }

    // Bare headings / inline spans get a crisp outward halo so outlines never cut across glyphs.
    const padX = isBoxElement ? 0 : targetRect.height >= 28 ? 6 : 3;
    const padY = isBoxElement ? 0 : targetRect.height >= 28 ? 3 : 1;

    const box: SimpleRect = {
        left: targetRect.left - padX,
        top: targetRect.top - padY,
        width: targetRect.width + padX * 2,
        height: targetRect.height + padY * 2,
    };

    const margin = 4;
    const maxLeft = Math.max(margin, viewportWidth - pillWidth - margin);
    const pillLeft = Math.min(Math.max(box.left + pillIndent, margin), maxLeft);

    const topCandidateY = box.top - pillHeight - pillGap;
    const bottomGap = isBoxElement ? Math.max(pillGap, 2) : 2;
    const bottomCandidateY = box.top + box.height + bottomGap;

    const topCandidateRect: SimpleRect = {
        left: pillLeft,
        top: topCandidateY,
        width: pillWidth,
        height: pillHeight,
    };

    const topFitsViewport = topCandidateY >= margin;
    const bottomFitsViewport = bottomCandidateY + pillHeight <= viewportHeight - margin;

    const topOverlapsObstacle = obstacleRects.some((obs) => rectsOverlap(topCandidateRect, obs));

    let side: 'top' | 'bottom' = 'top';
    let pillTop = topCandidateY;

    if ((!topFitsViewport || topOverlapsObstacle) && bottomFitsViewport) {
        side = 'bottom';
        pillTop = bottomCandidateY;
    } else if (!topFitsViewport && !bottomFitsViewport) {
        side = 'top';
        pillTop = Math.max(margin, Math.min(topCandidateY, viewportHeight - pillHeight - margin));
    }

    return {
        visible: true,
        box,
        pill: {
            left: pillLeft,
            top: pillTop,
            side,
        },
    };
}
