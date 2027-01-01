import * as React from 'react';
import {
    ArrowDown,
    ArrowUp,
    EyeOff,
    Layers,
    User,
    type LucideIcon,
} from 'lucide-react';
import { iconForBlock } from '@/components/editor/blockIcons';
import { iconForFieldType } from '@/lib/fieldTypeIcon';
import {
    buildReferencedEntryIndex,
    computeOverlayGeometry,
    humanizeHandle,
    matchHrefToReferencedEntry,
    previewTargetsEqual,
    resolveBlockTarget,
    resolveFieldTarget,
    templateFieldPathCandidates,
    type BlockQuickAction,
    type ComputedOverlayGeometry,
    type PreviewReferencedEntry,
    type PreviewSelectionOrigin,
    type PreviewTarget,
    type ReferencedEntryIndex,
    type ResolvedPreviewBlock,
    type SimpleRect,
} from '@/lib/previewClickToEdit';
import { cn } from '@/lib/utils';
import type { FieldType, ResolvedBlueprintDef } from '@/types/blueprint';

const MARKER_SELECTOR = '[data-stoke-field], [data-stoke-block], [data-stoke-entry]';
const OBSTACLE_SELECTOR =
    'h1, h2, h3, h4, h5, h6, p, li, blockquote, header, nav, figure, table, aside, section, [data-stoke-field], [data-stoke-block], [data-stoke-entry]';

function escapeAttrValue(value: string): string {
    if (typeof CSS !== 'undefined' && typeof CSS.escape === 'function') {
        return CSS.escape(value);
    }
    return value.replace(/["\\]/g, '\\$&');
}

function iconForField(handle: string, fieldType: FieldType | 'status'): LucideIcon {
    const leaf = (handle.split('.').pop() ?? handle).toLowerCase();
    if (leaf === 'author' || leaf === 'authors' || leaf === 'byline') {
        return User;
    }
    return iconForFieldType(fieldType === 'status' ? 'select' : fieldType);
}

const EMPTY_REFERENCED_ENTRY_INDEX: ReferencedEntryIndex = buildReferencedEntryIndex([]);

/**
 * Realm-safe Element check for nodes originating inside an iframe's `contentDocument`
 * (where `el instanceof window.HTMLElement` is always `false` in real browsers) and SVG elements.
 */
function isDomElement(value: unknown): value is Element {
    return typeof value === 'object' && value !== null && (value as Node).nodeType === 1;
}

function readTargetFromElement(
    el: Element,
    referencedIndex: ReferencedEntryIndex,
    allowEntries: boolean,
): PreviewTarget | null {
    const fieldAttr = el.getAttribute('data-stoke-field')?.trim();
    if (fieldAttr) {
        return {
            kind: 'field',
            fieldPath: fieldAttr,
            labelOverride: el.getAttribute('data-stoke-label')?.trim() || null,
        };
    }
    const blockAttr = el.getAttribute('data-stoke-block')?.trim();
    if (blockAttr) {
        return {
            kind: 'block',
            blockId: blockAttr,
            blockType: el.getAttribute('data-stoke-block-type')?.trim() || null,
            blockField: el.getAttribute('data-stoke-block-field')?.trim() || null,
        };
    }
    if (allowEntries) {
        const entryAttr = el.getAttribute('data-stoke-entry')?.trim();
        if (entryAttr && referencedIndex.byId.has(entryAttr)) {
            return {
                kind: 'entry',
                entryId: entryAttr,
                collection: el.getAttribute('data-stoke-entry-collection')?.trim() || null,
                labelOverride: el.getAttribute('data-stoke-label')?.trim() || null,
            };
        }
    }
    return null;
}

function getIframeOrigin(doc: Document, win: Window): string {
    const origin = doc.location?.origin || win.location?.origin;
    if (origin && origin !== 'null') return origin;
    if (typeof window !== 'undefined' && window.location?.origin) {
        return window.location.origin;
    }
    return 'http://localhost';
}

function resolveInteractiveElement(
    rawTarget: EventTarget | null,
    doc: Document,
    win: Window,
    referencedIndex: ReferencedEntryIndex,
    allowEntries: boolean,
): { element: Element; target: PreviewTarget } | null {
    if (!rawTarget) return null;
    const node = rawTarget as Node;
    const startEl = isDomElement(node) ? node : (node.parentElement ?? null);
    if (!startEl) return null;

    // Walk up explicit markers, skipping any unauthorized or disabled `data-stoke-entry` elements.
    let explicitEl: Element | null = startEl.closest(MARKER_SELECTOR);
    let explicitTarget: PreviewTarget | null = null;
    while (explicitEl) {
        const candidate = readTargetFromElement(explicitEl, referencedIndex, allowEntries);
        if (candidate) {
            explicitTarget = candidate;
            break;
        }
        explicitEl = explicitEl.parentElement?.closest(MARKER_SELECTOR) ?? null;
    }

    // Check for an `<a href>` link matching an entry rendered from `collection()` / relations.
    let linkMatch: { element: Element; entry: PreviewReferencedEntry } | null = null;
    if (allowEntries && referencedIndex.size > 0) {
        const anchor = startEl.closest('a[href]');
        if (isDomElement(anchor) && !anchor.closest('nav')) {
            const matched = matchHrefToReferencedEntry(
                anchor.getAttribute('href'),
                getIframeOrigin(doc, win),
                referencedIndex,
            );
            if (matched) {
                linkMatch = { element: anchor, entry: matched };
            }
        }
    }

    if (linkMatch) {
        // Explicit `data-stoke-entry` wrapping an anchor to the same entry wins so the whole card highlights.
        if (
            isDomElement(explicitEl) &&
            explicitTarget?.kind === 'entry' &&
            explicitTarget.entryId === linkMatch.entry.id &&
            explicitEl.contains(linkMatch.element)
        ) {
            return { element: explicitEl, target: explicitTarget };
        }
        // Inside an explicit `data-stoke-field` (e.g. prose links inside body), keep the field target.
        if (
            isDomElement(explicitEl) &&
            explicitTarget?.kind === 'field' &&
            explicitEl.contains(linkMatch.element)
        ) {
            return { element: explicitEl, target: explicitTarget };
        }
        // Otherwise (no outer marker, or nested inside a `data-stoke-block` container), click through to the entry.
        if (!explicitEl || explicitEl.contains(linkMatch.element)) {
            return {
                element: linkMatch.element,
                target: {
                    kind: 'entry',
                    entryId: linkMatch.entry.id,
                    collection: linkMatch.entry.collection,
                },
            };
        }
    }

    if (isDomElement(explicitEl) && explicitTarget) {
        return { element: explicitEl, target: explicitTarget };
    }

    return null;
}

function countInteractiveTargets(
    doc: Document,
    win: Window,
    referencedIndex: ReferencedEntryIndex,
    allowEntries: boolean,
): number {
    let count = doc.querySelectorAll('[data-stoke-field], [data-stoke-block]').length;
    if (!allowEntries || referencedIndex.size === 0) {
        return count;
    }

    const entryMarkers = doc.querySelectorAll('[data-stoke-entry]');
    for (let i = 0; i < entryMarkers.length; i += 1) {
        const id = entryMarkers[i].getAttribute('data-stoke-entry')?.trim();
        if (id && referencedIndex.byId.has(id)) {
            count += 1;
        }
    }

    const origin = getIframeOrigin(doc, win);
    const anchors = doc.querySelectorAll('a[href]');
    for (let i = 0; i < anchors.length; i += 1) {
        const anchor = anchors[i];
        if (anchor.closest('nav') || anchor.closest('[data-stoke-field]')) {
            continue;
        }
        if (matchHrefToReferencedEntry(anchor.getAttribute('href'), origin, referencedIndex)) {
            count += 1;
        }
    }

    return count;
}

function findElementForTarget(
    doc: Document,
    win: Window,
    target: PreviewTarget,
    referencedIndex: ReferencedEntryIndex,
): Element | null {
    if (target.kind === 'entry') {
        const byMarker = doc.querySelector(
            `[data-stoke-entry="${escapeAttrValue(target.entryId)}"]`,
        );
        if (byMarker) return byMarker;

        const origin = getIframeOrigin(doc, win);
        const anchors = doc.querySelectorAll('a[href]');
        for (let i = 0; i < anchors.length; i += 1) {
            const anchor = anchors[i];
            if (anchor.closest('nav') || anchor.closest('[data-stoke-field]')) continue;
            const matched = matchHrefToReferencedEntry(
                anchor.getAttribute('href'),
                origin,
                referencedIndex,
            );
            if (matched?.id === target.entryId) {
                return anchor;
            }
        }
        return null;
    }

    if (target.kind === 'block') {
        const byId = doc.querySelector(
            `[data-stoke-block="${escapeAttrValue(target.blockId)}"]`,
        );
        if (byId) return byId;
        if (target.blockType) {
            return doc.querySelector(
                `[data-stoke-block="${escapeAttrValue(target.blockType)}"]`,
            );
        }
        return null;
    }

    for (const candidate of templateFieldPathCandidates(target.fieldPath)) {
        const match = doc.querySelector(
            `[data-stoke-field="${escapeAttrValue(candidate)}"]`,
        );
        if (match) return match;
    }
    return null;
}

function isBoxLikeElement(
    el: Element,
    target: PreviewTarget,
    win: Window | null,
): boolean {
    if (target.kind === 'block') return true;
    const tag = el.tagName.toUpperCase();
    if (
        tag === 'SPAN' ||
        tag === 'A' ||
        tag === 'TIME' ||
        tag === 'EM' ||
        tag === 'STRONG' ||
        tag === 'H1' ||
        tag === 'H2' ||
        tag === 'H3' ||
        tag === 'H4' ||
        tag === 'H5' ||
        tag === 'H6' ||
        tag === 'P'
    ) {
        if (!win || typeof win.getComputedStyle !== 'function') {
            return false;
        }
        try {
            const style = win.getComputedStyle(el);
            if (style.display === 'inline') return false;
            const padTop = Number.parseFloat(style.paddingTop || '0');
            const padLeft = Number.parseFloat(style.paddingLeft || '0');
            return padTop >= 8 && padLeft >= 8;
        } catch {
            return false;
        }
    }
    return true;
}

function collectObstacleRects(doc: Document, targetEl: Element, targetRect: SimpleRect): SimpleRect[] {
    const out: SimpleRect[] = [];
    const nodes = doc.querySelectorAll(OBSTACLE_SELECTOR);
    for (let i = 0; i < nodes.length; i += 1) {
        const node = nodes[i];
        if (node === targetEl || node.contains(targetEl) || targetEl.contains(node)) {
            continue;
        }
        const r = node.getBoundingClientRect();
        if (r.width <= 0 || r.height <= 0) continue;
        // Only consider elements immediately above the target where a top-docked pill would land.
        if (r.bottom <= targetRect.top + 6 && r.bottom >= targetRect.top - 52) {
            out.push({
                left: r.left,
                top: r.top,
                width: r.width,
                height: r.height,
            });
        }
    }
    return out;
}

function getIframeDocumentSafe(iframe: HTMLIFrameElement | null): {
    doc: Document;
    win: Window;
} | null {
    if (!iframe) return null;
    try {
        const doc = iframe.contentDocument;
        const win = iframe.contentWindow;
        if (!doc || !win || !doc.body) return null;
        if (doc.location?.href === 'about:blank' && doc.body.childElementCount === 0) {
            return null;
        }
        return { doc, win };
    } catch {
        // Cross-origin frame — fail safely with zero overlays.
        return null;
    }
}

function estimatePillWidth(label: string, mono: string, extraText: string, hasActions: boolean): number {
    const textWidth = (label.length + mono.length + extraText.length) * 6.8;
    const baseChrome = 46;
    const actionsWidth = hasActions ? 76 : 0;
    return Math.max(96, Math.min(360, Math.round(textWidth + baseChrome + actionsWidth)));
}

export interface PreviewClickToEditOverlayProps {
    iframeRef: React.RefObject<HTMLIFrameElement | null>;
    enabled: boolean;
    /** Monotonic revision bumped ONLY on full iframe `load` when `contentDocument` changes. */
    iframeLoadRevision: number;
    /** Monotonic revision bumped after in-place `Idiomorph` morphs (refreshes geometry only). */
    morphRevision?: number;
    blueprint?: ResolvedBlueprintDef | null;
    data: Record<string, unknown>;
    /** Server-verified entries referenced during the preview render (`collection()`, relations, `stoke_entry()`). */
    referencedEntries?: readonly PreviewReferencedEntry[];
    selectedTarget: PreviewTarget | null;
    selectionOrigin: PreviewSelectionOrigin | null;
    readOnly?: boolean;
    onSelectTarget?: (target: PreviewTarget | null) => void;
    onSelectEntry?: (entry: PreviewReferencedEntry) => void;
    onBlockAction?: (resolved: ResolvedPreviewBlock, action: BlockQuickAction) => void;
    onMarkersCountChange?: (count: number | null) => void;
    onRequestCloseOverlayUi?: () => void;
    onToggleClickToEdit?: () => void;
}

interface OverlayPresentation {
    target: PreviewTarget;
    targetKey: string;
    usedPillWidth: number;
    geometry: ComputedOverlayGeometry;
    label: string;
    mono: string;
    actionLabel: string;
    icon: LucideIcon;
    isBlockBox: boolean;
    resolvedBlock: ResolvedPreviewBlock | null;
}

function overlayTargetKey(
    target: PreviewTarget,
    variant: 'selected' | 'hover',
    label: string,
    hasActions: boolean,
): string {
    const idPart =
        target.kind === 'block'
            ? `block:${target.blockId}`
            : target.kind === 'entry'
              ? `entry:${target.entryId}`
              : `field:${target.fieldPath}`;
    return `${variant}:${idPart}:${label}:${hasActions ? 'actions' : 'plain'}`;
}

/**
 * Idiomorph-safe parent-hosted Click-to-Edit overlay layer (v0.2, Paraframe `frame:br0qt008pt`,
 * `frame:2w7gt43uej`, `frame:kbaanixo7t`).
 *
 * Renders hover outlines, selected outlines, floating white/Ink pills, and block quick actions
 * (`↑`, `↓`, `EyeOff`) strictly in the parent Control Panel DOM aligned over the preview iframe,
 * never injecting `<script>` or `<style>` nodes into the preview document.
 */
export function PreviewClickToEditOverlay({
    iframeRef,
    enabled,
    iframeLoadRevision,
    morphRevision = 0,
    blueprint,
    data,
    referencedEntries = [],
    selectedTarget,
    selectionOrigin,
    readOnly = false,
    onSelectTarget,
    onSelectEntry,
    onBlockAction,
    onMarkersCountChange,
    onRequestCloseOverlayUi,
    onToggleClickToEdit,
}: PreviewClickToEditOverlayProps) {
    const [hoveredTarget, setHoveredTarget] = React.useState<PreviewTarget | null>(null);
    const [selectedOverlay, setSelectedOverlay] = React.useState<OverlayPresentation | null>(null);
    const [hoverOverlay, setHoverOverlay] = React.useState<OverlayPresentation | null>(null);

    const hoveredTargetRef = React.useRef<PreviewTarget | null>(null);
    hoveredTargetRef.current = hoveredTarget;

    const hoveredElementRef = React.useRef<Element | null>(null);

    const selectedTargetRef = React.useRef<PreviewTarget | null>(selectedTarget);
    selectedTargetRef.current = selectedTarget;

    const blueprintRef = React.useRef(blueprint);
    blueprintRef.current = blueprint;

    const dataRef = React.useRef(data);
    dataRef.current = data;

    const referencedEntryIndex = React.useMemo(
        () =>
            referencedEntries.length > 0
                ? buildReferencedEntryIndex(referencedEntries)
                : EMPTY_REFERENCED_ENTRY_INDEX,
        [referencedEntries],
    );
    const referencedEntryIndexRef = React.useRef<ReferencedEntryIndex>(referencedEntryIndex);
    referencedEntryIndexRef.current = referencedEntryIndex;

    const markerCountRef = React.useRef<number | null>(null);

    const onSelectTargetRef = React.useRef(onSelectTarget);
    onSelectTargetRef.current = onSelectTarget;

    const onSelectEntryRef = React.useRef(onSelectEntry);
    onSelectEntryRef.current = onSelectEntry;

    const onMarkersCountChangeRef = React.useRef(onMarkersCountChange);
    onMarkersCountChangeRef.current = onMarkersCountChange;

    const onRequestCloseRef = React.useRef(onRequestCloseOverlayUi);
    onRequestCloseRef.current = onRequestCloseOverlayUi;

    const onToggleClickToEditRef = React.useRef(onToggleClickToEdit);
    onToggleClickToEditRef.current = onToggleClickToEdit;

    const selectedPillRef = React.useRef<HTMLDivElement | null>(null);
    const hoverPillRef = React.useRef<HTMLDivElement | null>(null);
    const measuredPillWidthsRef = React.useRef<{
        selected?: { key: string; width: number };
        hover?: { key: string; width: number };
    }>({});
    const lastScrolledKeyRef = React.useRef<string | null>(null);

    const buildPresentation = React.useCallback(
        (
            doc: Document,
            win: Window,
            iframe: HTMLIFrameElement,
            target: PreviewTarget,
            variant: 'selected' | 'hover',
            preferredEl?: Element | null,
        ): OverlayPresentation | null => {
            const el =
                preferredEl && preferredEl.isConnected && doc.contains(preferredEl)
                    ? preferredEl
                    : findElementForTarget(doc, win, target, referencedEntryIndexRef.current);
            if (!el) return null;

            const rawRect = el.getBoundingClientRect();
            const targetRect: SimpleRect = {
                left: rawRect.left,
                top: rawRect.top,
                width: rawRect.width,
                height: rawRect.height,
            };

            const viewportWidth =
                iframe.clientWidth || win.innerWidth || doc.documentElement?.clientWidth || 690;
            const viewportHeight =
                iframe.clientHeight || win.innerHeight || doc.documentElement?.clientHeight || 800;

            const bp = blueprintRef.current;
            const currentData = dataRef.current;

            let label: string;
            let mono: string;
            let actionLabel = 'Click to edit';
            let icon: LucideIcon;
            let resolvedBlock: ResolvedPreviewBlock | null = null;

            if (target.kind === 'entry') {
                const refEntry = referencedEntryIndexRef.current.byId.get(target.entryId);
                if (!refEntry) return null;
                label = target.labelOverride?.trim() || refEntry.title;
                mono = refEntry.collection;
                actionLabel = refEntry.canEdit ? 'Click to edit' : 'Click to view';
                icon = Layers;
            } else if (target.kind === 'block') {
                resolvedBlock = bp
                    ? resolveBlockTarget(
                          bp,
                          currentData,
                          target.blockId,
                          target.blockType,
                          target.blockField,
                      )
                    : null;
                const effectiveType = resolvedBlock?.blockType ?? target.blockType ?? 'block';
                label = resolvedBlock?.blockTitle ?? humanizeHandle(effectiveType);
                mono = 'block';
                icon = iconForBlock({
                    handle: effectiveType,
                    icon: resolvedBlock?.blockIcon ?? null,
                });
            } else {
                const resolvedField = bp
                    ? resolveFieldTarget(bp, target.fieldPath, target.labelOverride)
                    : null;
                label =
                    resolvedField?.label ??
                    target.labelOverride?.trim() ??
                    humanizeHandle(target.fieldPath);
                mono = resolvedField?.handle ?? target.fieldPath;
                icon = iconForField(mono, resolvedField?.fieldType ?? 'text');
            }

            const isBox = isBoxLikeElement(el, target, win);
            const hasActions = variant === 'selected' && target.kind === 'block' && Boolean(resolvedBlock);
            const targetKey = overlayTargetKey(target, variant, label, hasActions);
            const cachedMeasurement = measuredPillWidthsRef.current[variant];
            const measuredWidth =
                cachedMeasurement && cachedMeasurement.key === targetKey
                    ? cachedMeasurement.width
                    : undefined;
            const pillWidth =
                measuredWidth && measuredWidth > 0
                    ? measuredWidth
                    : estimatePillWidth(
                          label,
                          mono,
                          variant === 'hover' ? actionLabel : '',
                          hasActions,
                      );

            const obstacles = collectObstacleRects(doc, el, targetRect);
            const geometry = computeOverlayGeometry({
                targetRect,
                viewportWidth,
                viewportHeight,
                isBoxElement: isBox,
                pillHeight: 24,
                pillWidth,
                pillGap: variant === 'selected' && target.kind === 'block' ? 0 : 4,
                pillIndent: variant === 'selected' ? (isBox ? 8 : 0) : 0,
                obstacleRects: obstacles,
            });

            if (!geometry.visible) {
                return null;
            }

            return {
                target,
                targetKey,
                usedPillWidth: pillWidth,
                geometry,
                label,
                mono,
                actionLabel,
                icon,
                isBlockBox: isBox,
                resolvedBlock,
            };
        },
        [],
    );

    const refreshGeometryAndMarkers = React.useCallback(
        (recomputeMarkers = true) => {
            if (!enabled) {
                markerCountRef.current = null;
                setSelectedOverlay(null);
                setHoverOverlay(null);
                return;
            }

            const iframe = iframeRef.current;
            const ctx = getIframeDocumentSafe(iframe);
            if (!iframe || !ctx) {
                markerCountRef.current = null;
                onMarkersCountChangeRef.current?.(null);
                setSelectedOverlay(null);
                setHoverOverlay(null);
                return;
            }

            const { doc, win } = ctx;
            let markerCount = markerCountRef.current;
            if (recomputeMarkers || markerCount === null) {
                markerCount = countInteractiveTargets(
                    doc,
                    win,
                    referencedEntryIndexRef.current,
                    Boolean(onSelectEntryRef.current),
                );
                markerCountRef.current = markerCount;
                onMarkersCountChangeRef.current?.(markerCount);
            }

            if (markerCount === 0) {
                setSelectedOverlay(null);
                setHoverOverlay(null);
                if (doc.documentElement) {
                    doc.documentElement.style.cursor = '';
                }
                return;
            }

            const curSelected = selectedTargetRef.current;
            const nextSelected = curSelected
                ? buildPresentation(doc, win, iframe, curSelected, 'selected')
                : null;
            setSelectedOverlay(nextSelected);

            const curHover = hoveredTargetRef.current;
            const showHover = curHover && !previewTargetsEqual(curHover, curSelected);
            const nextHover = showHover
                ? buildPresentation(doc, win, iframe, curHover, 'hover', hoveredElementRef.current)
                : null;
            setHoverOverlay(nextHover);
        },
        [buildPresentation, enabled, iframeRef],
    );

    // Clear hover immediately when Click to edit is turned OFF.
    React.useEffect(() => {
        if (!enabled) {
            hoveredElementRef.current = null;
            setHoveredTarget(null);
            setSelectedOverlay(null);
            setHoverOverlay(null);
        }
    }, [enabled]);

    // Attach same-origin iframe listeners, MutationObserver, and ResizeObserver when enabled.
    React.useEffect(() => {
        if (!enabled) {
            const ctx = getIframeDocumentSafe(iframeRef.current);
            if (ctx?.doc.documentElement) {
                ctx.doc.documentElement.style.cursor = '';
            }
            return undefined;
        }

        const iframe = iframeRef.current;
        const ctx = getIframeDocumentSafe(iframe);
        if (!iframe || !ctx) {
            onMarkersCountChangeRef.current?.(null);
            return undefined;
        }

        const { doc, win } = ctx;
        let rafId: number | null = null;
        let pendingRecomputeMarkers = false;

        const scheduleRefresh = (recomputeMarkers = false) => {
            if (recomputeMarkers) {
                pendingRecomputeMarkers = true;
            }
            if (rafId !== null) return;
            rafId = window.requestAnimationFrame(() => {
                rafId = null;
                const shouldRecount = pendingRecomputeMarkers;
                pendingRecomputeMarkers = false;
                refreshGeometryAndMarkers(shouldRecount);
            });
        };
        const scheduleGeometryOnly = () => scheduleRefresh(false);
        const scheduleWithMarkerScan = () => scheduleRefresh(true);

        const setCursorPointer = (active: boolean) => {
            try {
                if (doc.documentElement) {
                    doc.documentElement.style.cursor = active ? 'pointer' : '';
                }
            } catch {
                // Ignore read-only style errors.
            }
        };

        const onPointerMove = (event: Event) => {
            const resolved = resolveInteractiveElement(
                event.target,
                doc,
                win,
                referencedEntryIndexRef.current,
                Boolean(onSelectEntryRef.current),
            );
            const nextTarget = resolved?.target ?? null;
            const nextElement = resolved?.element ?? null;
            setCursorPointer(Boolean(nextTarget));
            if (
                !previewTargetsEqual(hoveredTargetRef.current, nextTarget) ||
                hoveredElementRef.current !== nextElement
            ) {
                hoveredTargetRef.current = nextTarget;
                hoveredElementRef.current = nextElement;
                setHoveredTarget(nextTarget);
                scheduleGeometryOnly();
            }
        };

        const onPointerLeave = () => {
            setCursorPointer(false);
            if (hoveredTargetRef.current !== null || hoveredElementRef.current !== null) {
                hoveredTargetRef.current = null;
                hoveredElementRef.current = null;
                setHoveredTarget(null);
                scheduleGeometryOnly();
            }
        };

        const onClickCapture = (event: MouseEvent) => {
            // Allow modified or non-primary clicks (e.g. Cmd/Ctrl+Click to open in new tab) to behave natively.
            if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) {
                return;
            }

            const resolved = resolveInteractiveElement(
                event.target,
                doc,
                win,
                referencedEntryIndexRef.current,
                Boolean(onSelectEntryRef.current),
            );
            if (!resolved) {
                if (selectedTargetRef.current !== null) {
                    onSelectTargetRef.current?.(null);
                }
                // While Click to edit is ON, also block accidental navigation on unannotated `<a href>`
                // links (e.g. site header nav) so the preview iframe never leaves `/cp/preview/{token}`.
                const targetNode = event.target as Node | null;
                const el = isDomElement(targetNode)
                    ? targetNode
                    : (targetNode?.parentElement ?? null);
                if (el?.closest?.('a[href]')) {
                    event.preventDefault();
                }
                return;
            }

            const nextTarget = resolved.target;

            // Always prevent accidental navigation when clicking an annotated field/block/entry (even inside <a>).
            event.preventDefault();
            event.stopPropagation();

            if (nextTarget.kind === 'entry') {
                const refEntry = referencedEntryIndexRef.current.byId.get(nextTarget.entryId);
                if (refEntry && onSelectEntryRef.current) {
                    hoveredTargetRef.current = null;
                    hoveredElementRef.current = null;
                    setHoveredTarget(null);
                    setHoverOverlay(null);
                    onSelectEntryRef.current(refEntry);
                    return;
                }
            }

            onSelectTargetRef.current?.(nextTarget);
        };

        const onKeyDown = (event: KeyboardEvent) => {
            if (event.key === 'Escape') {
                event.preventDefault();
                onRequestCloseRef.current?.();
                onSelectTargetRef.current?.(null);
            } else if (
                (event.metaKey || event.ctrlKey) &&
                event.shiftKey &&
                !event.altKey &&
                event.key.toLowerCase() === 'e'
            ) {
                event.preventDefault();
                onToggleClickToEditRef.current?.();
            }
        };

        doc.addEventListener('pointermove', onPointerMove, { passive: true });
        doc.addEventListener('pointerleave', onPointerLeave, { passive: true });
        doc.addEventListener('click', onClickCapture, true);
        doc.addEventListener('keydown', onKeyDown);
        win.addEventListener('scroll', scheduleGeometryOnly, { passive: true });
        win.addEventListener('resize', scheduleGeometryOnly, { passive: true });

        let mutationObserver: MutationObserver | null = null;
        if (typeof MutationObserver !== 'undefined' && doc.body) {
            mutationObserver = new MutationObserver(scheduleWithMarkerScan);
            mutationObserver.observe(doc.body, {
                childList: true,
                subtree: true,
                characterData: true,
                attributes: true,
                attributeFilter: [
                    'data-stoke-field',
                    'data-stoke-label',
                    'data-stoke-block',
                    'data-stoke-block-type',
                    'data-stoke-block-field',
                    'data-stoke-entry',
                    'data-stoke-entry-collection',
                    'href',
                    'class',
                    'style',
                ],
            });
        }

        let resizeObserver: ResizeObserver | null = null;
        if (typeof ResizeObserver !== 'undefined') {
            resizeObserver = new ResizeObserver(scheduleGeometryOnly);
            resizeObserver.observe(iframe);
            if (doc.documentElement) {
                resizeObserver.observe(doc.documentElement);
            }
        }

        return () => {
            if (rafId !== null) {
                window.cancelAnimationFrame(rafId);
            }
            setCursorPointer(false);
            doc.removeEventListener('pointermove', onPointerMove);
            doc.removeEventListener('pointerleave', onPointerLeave);
            doc.removeEventListener('click', onClickCapture, true);
            doc.removeEventListener('keydown', onKeyDown);
            win.removeEventListener('scroll', scheduleGeometryOnly);
            win.removeEventListener('resize', scheduleGeometryOnly);
            mutationObserver?.disconnect();
            resizeObserver?.disconnect();
        };
    }, [enabled, iframeRef, iframeLoadRevision, refreshGeometryAndMarkers]);

    // Recompute marker counts and overlays whenever structural inputs change.
    React.useEffect(() => {
        refreshGeometryAndMarkers(true);
    }, [
        blueprint,
        data,
        enabled,
        iframeLoadRevision,
        morphRevision,
        onSelectEntry,
        referencedEntryIndex,
        refreshGeometryAndMarkers,
    ]);

    // Recompute overlay geometry only on hover/selection changes without rescanning DOM markers.
    React.useEffect(() => {
        refreshGeometryAndMarkers(false);
    }, [hoveredTarget, refreshGeometryAndMarkers, selectedTarget]);

    // Post-paint refinement: once a newly mounted pill is measured in the DOM, re-solve geometry once
    // if its real rendered width differs meaningfully from the initial estimate.
    React.useLayoutEffect(() => {
        if (!enabled) return;
        let needsRefresh = false;

        if (selectedOverlay && selectedPillRef.current) {
            const actualWidth = selectedPillRef.current.offsetWidth;
            if (actualWidth > 0) {
                const prev = measuredPillWidthsRef.current.selected;
                if (
                    !prev ||
                    prev.key !== selectedOverlay.targetKey ||
                    Math.abs(prev.width - actualWidth) > 2
                ) {
                    measuredPillWidthsRef.current.selected = {
                        key: selectedOverlay.targetKey,
                        width: actualWidth,
                    };
                    if (Math.abs(selectedOverlay.usedPillWidth - actualWidth) > 2) {
                        needsRefresh = true;
                    }
                }
            }
        }

        if (hoverOverlay && hoverPillRef.current) {
            const actualWidth = hoverPillRef.current.offsetWidth;
            if (actualWidth > 0) {
                const prev = measuredPillWidthsRef.current.hover;
                if (
                    !prev ||
                    prev.key !== hoverOverlay.targetKey ||
                    Math.abs(prev.width - actualWidth) > 2
                ) {
                    measuredPillWidthsRef.current.hover = {
                        key: hoverOverlay.targetKey,
                        width: actualWidth,
                    };
                    if (Math.abs(hoverOverlay.usedPillWidth - actualWidth) > 2) {
                        needsRefresh = true;
                    }
                }
            }
        }

        if (needsRefresh) {
            refreshGeometryAndMarkers();
        }
    }, [enabled, hoverOverlay, refreshGeometryAndMarkers, selectedOverlay]);

    // Smoothly scroll out-of-view preview target into view on Editor -> Preview focus sync
    // without fighting manual scrolling when already visible.
    React.useEffect(() => {
        if (!enabled || selectionOrigin !== 'editor' || !selectedTarget) {
            lastScrolledKeyRef.current = null;
            return;
        }
        const scrollKey =
            selectedTarget.kind === 'block'
                ? `block:${selectedTarget.blockId}`
                : selectedTarget.kind === 'entry'
                  ? `entry:${selectedTarget.entryId}`
                  : `field:${selectedTarget.fieldPath}`;
        if (lastScrolledKeyRef.current === scrollKey) {
            return;
        }
        const iframe = iframeRef.current;
        const ctx = getIframeDocumentSafe(iframe);
        if (!iframe || !ctx) return;

        const el = findElementForTarget(ctx.doc, ctx.win, selectedTarget, referencedEntryIndexRef.current);
        if (!el) return;

        const rect = el.getBoundingClientRect();
        const vh = iframe.clientHeight || ctx.win.innerHeight || 800;
        const outOfView = rect.top < 28 || rect.bottom > vh - 16;
        lastScrolledKeyRef.current = scrollKey;

        if (outOfView && typeof el.scrollIntoView === 'function') {
            try {
                el.scrollIntoView({ behavior: 'smooth', block: 'nearest' });
            } catch {
                // Ignore scroll errors in JSDOM.
            }
            window.requestAnimationFrame(() => refreshGeometryAndMarkers());
        }
    }, [enabled, iframeRef, refreshGeometryAndMarkers, selectedTarget, selectionOrigin]);

    if (!enabled) {
        return null;
    }

    return (
        <div
            data-preview-click-to-edit-layer=""
            aria-hidden={!selectedOverlay && !hoverOverlay}
            className="pointer-events-none absolute inset-0 z-20 overflow-hidden"
        >
            {/* Hover state (`frame:br0qt008pt`): 1.5px dashed coral outline + white tag pill */}
            {hoverOverlay && (
                <>
                    <div
                        data-preview-overlay="hover-outline"
                        style={{
                            left: `${hoverOverlay.geometry.box.left}px`,
                            top: `${hoverOverlay.geometry.box.top}px`,
                            width: `${hoverOverlay.geometry.box.width}px`,
                            height: `${hoverOverlay.geometry.box.height}px`,
                        }}
                        className={cn(
                            'pointer-events-none absolute border-[1.5px] border-dashed border-signal-strong transition-[left,top,width,height] duration-75',
                            hoverOverlay.isBlockBox ? 'rounded-md' : 'rounded-sm',
                        )}
                    />
                    <div
                        ref={hoverPillRef}
                        data-preview-overlay="hover-pill"
                        data-pill-side={hoverOverlay.geometry.pill.side}
                        style={{
                            left: `${hoverOverlay.geometry.pill.left}px`,
                            top: `${hoverOverlay.geometry.pill.top}px`,
                        }}
                        className="pointer-events-none absolute inline-flex h-6 items-center gap-1.5 whitespace-nowrap rounded-sm border border-border-strong bg-surface px-2 text-xs font-medium leading-4 text-ink shadow-sm"
                    >
                        <hoverOverlay.icon
                            className="h-3.5 w-3.5 shrink-0 text-ink-secondary"
                            strokeWidth={1.5}
                            aria-hidden="true"
                        />
                        <span>{hoverOverlay.label}</span>
                        <code className="font-mono text-[11px] font-normal leading-4 text-ink-muted">
                            {hoverOverlay.mono}
                        </code>
                        <span
                            className="mx-0.5 h-3 w-px shrink-0 bg-border-strong"
                            aria-hidden="true"
                        />
                        <span className="font-normal text-ink-muted">
                            {hoverOverlay.actionLabel}
                        </span>
                    </div>
                </>
            )}

            {/* Selected / linked state (`frame:br0qt008pt`, `frame:2w7gt43uej`): 1.5px solid coral outline + faint wash + dark Ink pill */}
            {selectedOverlay && (
                <>
                    <div
                        data-preview-overlay="selected-outline"
                        style={{
                            left: `${selectedOverlay.geometry.box.left}px`,
                            top: `${selectedOverlay.geometry.box.top}px`,
                            width: `${selectedOverlay.geometry.box.width}px`,
                            height: `${selectedOverlay.geometry.box.height}px`,
                        }}
                        className={cn(
                            'pointer-events-none absolute border-[1.5px] border-solid border-signal-strong bg-signal/[0.07] transition-[left,top,width,height] duration-75 dark:bg-signal/[0.10]',
                            selectedOverlay.isBlockBox ? 'rounded-md' : 'rounded-[4px]',
                        )}
                    />
                    <div
                        ref={selectedPillRef}
                        role={selectedOverlay.target.kind === 'block' ? 'toolbar' : 'status'}
                        aria-label={
                            selectedOverlay.target.kind === 'block'
                                ? `${selectedOverlay.label} block`
                                : `${selectedOverlay.label} field`
                        }
                        data-preview-overlay="selected-pill"
                        data-pill-side={selectedOverlay.geometry.pill.side}
                        style={{
                            left: `${selectedOverlay.geometry.pill.left}px`,
                            top: `${selectedOverlay.geometry.pill.top}px`,
                        }}
                        className={cn(
                            'absolute inline-flex h-6 items-center gap-1.5 whitespace-nowrap rounded-sm border border-floating-bar-border/60 bg-floating-bar text-xs font-medium leading-4 text-floating-bar-ink shadow-sm',
                            selectedOverlay.target.kind === 'block'
                                ? 'pointer-events-auto pl-2 pr-0.5'
                                : 'pointer-events-none px-2',
                        )}
                    >
                        <selectedOverlay.icon
                            className="h-3.5 w-3.5 shrink-0 text-floating-bar-ink"
                            strokeWidth={1.5}
                            aria-hidden="true"
                        />
                        <span>{selectedOverlay.label}</span>
                        <code className="font-mono text-[11px] font-normal leading-4 text-floating-bar-muted">
                            {selectedOverlay.mono}
                        </code>

                        {selectedOverlay.target.kind === 'block' && selectedOverlay.resolvedBlock && (
                            <>
                                <span
                                    className="ml-0.5 h-3 w-px shrink-0 bg-floating-bar-muted/35"
                                    aria-hidden="true"
                                />
                                <div className="-ml-1 flex items-center">
                                    <button
                                        type="button"
                                        title="Move up"
                                        aria-label="Move up"
                                        disabled={readOnly || !selectedOverlay.resolvedBlock.canMoveUp}
                                        onClick={(e) => {
                                            e.preventDefault();
                                            e.stopPropagation();
                                            if (selectedOverlay.resolvedBlock) {
                                                onBlockAction?.(
                                                    selectedOverlay.resolvedBlock,
                                                    'move-up',
                                                );
                                            }
                                        }}
                                        className="grid h-[22px] w-[22px] place-items-center rounded-[4px] text-floating-bar-muted transition-colors hover:bg-floating-bar-ink/10 hover:text-floating-bar-ink disabled:pointer-events-none disabled:opacity-35 cursor-pointer"
                                    >
                                        <ArrowUp
                                            className="h-3.5 w-3.5"
                                            strokeWidth={1.5}
                                            aria-hidden="true"
                                        />
                                    </button>
                                    <button
                                        type="button"
                                        title="Move down"
                                        aria-label="Move down"
                                        disabled={
                                            readOnly || !selectedOverlay.resolvedBlock.canMoveDown
                                        }
                                        onClick={(e) => {
                                            e.preventDefault();
                                            e.stopPropagation();
                                            if (selectedOverlay.resolvedBlock) {
                                                onBlockAction?.(
                                                    selectedOverlay.resolvedBlock,
                                                    'move-down',
                                                );
                                            }
                                        }}
                                        className="grid h-[22px] w-[22px] place-items-center rounded-[4px] text-floating-bar-muted transition-colors hover:bg-floating-bar-ink/10 hover:text-floating-bar-ink disabled:pointer-events-none disabled:opacity-35 cursor-pointer"
                                    >
                                        <ArrowDown
                                            className="h-3.5 w-3.5"
                                            strokeWidth={1.5}
                                            aria-hidden="true"
                                        />
                                    </button>
                                    <button
                                        type="button"
                                        title="Hide"
                                        aria-label="Hide"
                                        disabled={readOnly || !selectedOverlay.resolvedBlock.enabled}
                                        onClick={(e) => {
                                            e.preventDefault();
                                            e.stopPropagation();
                                            if (selectedOverlay.resolvedBlock) {
                                                onBlockAction?.(
                                                    selectedOverlay.resolvedBlock,
                                                    'hide',
                                                );
                                            }
                                        }}
                                        className="grid h-[22px] w-[22px] place-items-center rounded-[4px] text-floating-bar-muted transition-colors hover:bg-floating-bar-ink/10 hover:text-floating-bar-ink disabled:pointer-events-none disabled:opacity-35 cursor-pointer"
                                    >
                                        <EyeOff
                                            className="h-3.5 w-3.5"
                                            strokeWidth={1.5}
                                            aria-hidden="true"
                                        />
                                    </button>
                                </div>
                            </>
                        )}
                    </div>
                </>
            )}
        </div>
    );
}
