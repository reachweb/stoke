import * as React from 'react';
import { router } from '@inertiajs/react';
import { AlertTriangle } from 'lucide-react';
import { toast } from 'sonner';
import {
    AlertDialog,
    AlertDialogAction,
    AlertDialogCancel,
    AlertDialogContent,
    AlertDialogDescription,
    AlertDialogFooter,
    AlertDialogHeader,
    AlertDialogTitle,
} from '@/components/ui/alert-dialog';
import { Kbd } from '@/components/ui/kbd';
import { useReturnFocus } from '@/hooks/useReturnFocus';
import type { ElementSummary } from '@/types/blueprint';

/** Locked Craft 5 stacking ceiling (`R4.1 §5.2`): depths 0, 1, 2. */
export const MAX_SLIDEOUT_DEPTH = 3;

export interface SlideoutLayer {
    id: string;
    title: string;
    subtitle?: string;
    /** Optional content after the subtitle (e.g. a link to the term's public page). */
    headerMeta?: React.ReactNode;
    /** Omits the pill or breadcrumb above the title, for slideouts about the page itself. */
    hideTrail?: boolean;
    /** Optional max-width utility overriding the default 672px panel width (e.g. `max-w-[480px]`). */
    widthClass?: string;
    /** Omits the default SlideoutDrawer header when `renderContent` renders its own accessible header. */
    hideDefaultHeader?: boolean;
    /** Parent context label shown in depth-0 pill (`Opened from: Articles`). */
    parentTitle?: string;
    /** Target full-editor URL (used when max nesting depth is reached or when expanding). */
    editUrl?: string;
    /** JSON GET/PUT endpoint for entry slideouts. */
    jsonUrl?: string;
    collection?: string;
    entryId?: string;
    isDirty: boolean;
    dirtyCount?: number;
    /** Optional async save handler invoked by the unsaved-changes dialog's "Save & Close". */
    onRequestSave?: () => Promise<boolean>;
    /** Called after a successful JSON save so parent relation chips refresh without page reload. */
    onSaved?: (summary: ElementSummary) => void;
    /** Custom body renderer for non-entry slideouts (e.g., asset picker, focal point). */
    renderContent?: (helpers: {
        layerId: string;
        depth: number;
        setDirty: (dirty: boolean, count?: number) => void;
        registerSaveHandler: (fn: (() => Promise<boolean>) | undefined) => void;
        close: () => void;
    }) => React.ReactNode;
    /** Element focused prior to opening, restored on close. */
    openerElement?: HTMLElement | null;
}

export interface OpenEntrySlideoutOptions {
    title: string;
    subtitle?: string;
    parentTitle?: string;
    collection: string;
    entryId: string;
    jsonUrl: string;
    editUrl: string;
    onSaved?: (summary: ElementSummary) => void;
    /** Control to focus on close; defaults to the focused element. */
    openerElement?: HTMLElement | null;
}

export interface OpenCustomSlideoutOptions {
    id?: string;
    title: string;
    subtitle?: string;
    parentTitle?: string;
    editUrl?: string;
    hideTrail?: boolean;
    widthClass?: string;
    hideDefaultHeader?: boolean;
    /** Control to focus on close; defaults to the focused element. */
    openerElement?: HTMLElement | null;
    renderContent: NonNullable<SlideoutLayer['renderContent']>;
}

interface SlideoutStackContextValue {
    layers: SlideoutLayer[];
    openEntrySlideout: (opts: OpenEntrySlideoutOptions) => string | null;
    openCustomSlideout: (opts: OpenCustomSlideoutOptions) => string | null;
    updateLayer: (id: string, patch: Partial<Pick<SlideoutLayer, 'title' | 'subtitle' | 'headerMeta' | 'isDirty' | 'dirtyCount' | 'onRequestSave'>>) => void;
    requestClose: (id?: string) => void;
    forcePopLayer: (id?: string) => void;
    hasDirtySlideouts: boolean;
}

const SlideoutStackContext = React.createContext<SlideoutStackContextValue | null>(null);

let slideoutSeq = 1;

/**
 * Manages the Craft 5-style stacked `SlideoutDrawer` lifecycle (`R4.1 §5.2`):
 * - Enforces `MAX_SLIDEOUT_DEPTH = 3` (`depth ∈ {0, 1, 2}`), offering "Open in full editor" toast beyond depth 3
 * - Coordinates per-layer dirty state and the `z-[120]` unsaved-changes `AlertDialog`
 * - Restores DOM focus to the opener trigger upon closing a layer
 */
export function SlideoutStackProvider({ children }: { children: React.ReactNode }) {
    const [layers, setLayers] = React.useState<SlideoutLayer[]>([]);
    const [confirmLayerId, setConfirmLayerId] = React.useState<string | null>(null);
    const [savingAndClosing, setSavingAndClosing] = React.useState(false);
    const { setOpener: setConfirmOpener, onCloseAutoFocus: onConfirmCloseAutoFocus } =
        useReturnFocus();

    const layersRef = React.useRef(layers);
    layersRef.current = layers;

    const restoreFocus = React.useCallback((opener?: HTMLElement | null) => {
        if (opener && opener.isConnected) {
            requestAnimationFrame(() => {
                opener.focus();
            });
        }
    }, []);

    const pushLayer = React.useCallback(
        (layerInit: Omit<SlideoutLayer, 'id' | 'isDirty'> & { id?: string }): string | null => {
            if (layersRef.current.length >= MAX_SLIDEOUT_DEPTH) {
                toast.warning('Maximum slideout nesting reached (3 levels).', {
                    action: layerInit.editUrl
                        ? {
                              label: 'Open in full editor',
                              onClick: () => router.visit(layerInit.editUrl!),
                          }
                        : undefined,
                });
                return null;
            }

            const id = layerInit.id ?? `slideout-${slideoutSeq++}`;
            if (layersRef.current.some((existing) => existing.id === id)) {
                return id;
            }
            const opener =
                layerInit.openerElement ??
                (typeof document !== 'undefined' && document.activeElement instanceof HTMLElement
                    ? document.activeElement
                    : null);

            const nextLayer: SlideoutLayer = {
                ...layerInit,
                id,
                isDirty: false,
                dirtyCount: 0,
                openerElement: opener,
            };

            setLayers((prev) =>
                prev.some((existing) => existing.id === id) ? prev : [...prev, nextLayer],
            );
            return id;
        },
        [],
    );

    const openEntrySlideout = React.useCallback(
        (opts: OpenEntrySlideoutOptions) => pushLayer(opts),
        [pushLayer],
    );

    const openCustomSlideout = React.useCallback(
        (opts: OpenCustomSlideoutOptions) => pushLayer(opts),
        [pushLayer],
    );

    const updateLayer = React.useCallback(
        (
            id: string,
            patch: Partial<
                Pick<
                    SlideoutLayer,
                    'title' | 'subtitle' | 'headerMeta' | 'isDirty' | 'dirtyCount' | 'onRequestSave'
                >
            >,
        ) => {
            setLayers((prev) => {
                let changed = false;
                const next = prev.map((layer) => {
                    if (layer.id !== id) return layer;
                    const patchEntries = Object.entries(patch) as Array<
                        [keyof typeof patch, unknown]
                    >;
                    if (patchEntries.every(([k, v]) => layer[k] === v)) {
                        return layer;
                    }
                    changed = true;
                    return { ...layer, ...patch };
                });
                return changed ? next : prev;
            });
        },
        [],
    );

    const forcePopLayer = React.useCallback(
        (targetId?: string) => {
            setConfirmLayerId((current) => (current === targetId || !targetId ? null : current));
            setLayers((prev) => {
                if (prev.length === 0) return prev;
                const idx = targetId
                    ? prev.findIndex((l) => l.id === targetId)
                    : prev.length - 1;
                if (idx === -1) return prev;
                const removed = prev[idx];
                restoreFocus(removed.openerElement);
                return [...prev.slice(0, idx), ...prev.slice(idx + 1)];
            });
        },
        [restoreFocus],
    );

    const requestClose = React.useCallback(
        (targetId?: string) => {
            const current = layersRef.current;
            if (current.length === 0) return;
            const layer = targetId
                ? current.find((l) => l.id === targetId)
                : current[current.length - 1];
            if (!layer) return;

            if (layer.isDirty) {
                setConfirmOpener(
                    document.activeElement instanceof HTMLElement ? document.activeElement : null,
                );
                setConfirmLayerId(layer.id);
                return;
            }
            forcePopLayer(layer.id);
        },
        [forcePopLayer, setConfirmOpener],
    );

    const confirmLayer = React.useMemo(
        () => layers.find((l) => l.id === confirmLayerId) ?? null,
        [layers, confirmLayerId],
    );

    const handleSaveAndClose = async () => {
        if (!confirmLayer) return;
        if (!confirmLayer.onRequestSave) {
            forcePopLayer(confirmLayer.id);
            return;
        }
        setSavingAndClosing(true);
        try {
            const saved = await confirmLayer.onRequestSave();
            if (saved) {
                forcePopLayer(confirmLayer.id);
            } else {
                // Keep slideout open so user sees validation errors inside the drawer (`R4.1 §5.2`).
                setConfirmLayerId(null);
            }
        } finally {
            setSavingAndClosing(false);
        }
    };

    const hasDirtySlideouts = React.useMemo(
        () => layers.some((layer) => layer.isDirty),
        [layers],
    );

    const value = React.useMemo<SlideoutStackContextValue>(
        () => ({
            layers,
            openEntrySlideout,
            openCustomSlideout,
            updateLayer,
            requestClose,
            forcePopLayer,
            hasDirtySlideouts,
        }),
        [
            layers,
            openEntrySlideout,
            openCustomSlideout,
            updateLayer,
            requestClose,
            forcePopLayer,
            hasDirtySlideouts,
        ],
    );

    return (
        <SlideoutStackContext.Provider value={value}>
            {children}

            {/* Per-layer Unsaved-Changes Confirmation Dialog (`z-[120]`, 480px, no blur) */}
            <AlertDialog
                open={Boolean(confirmLayer)}
                onOpenChange={(open) => {
                    if (!open) setConfirmLayerId(null);
                }}
            >
                <AlertDialogContent onCloseAutoFocus={onConfirmCloseAutoFocus}>
                    <AlertDialogHeader>
                        <div className="flex items-start gap-3.5">
                            <span
                                className="grid h-9 w-9 shrink-0 place-items-center rounded-md border border-warning-border bg-warning-soft text-draft"
                                aria-hidden="true"
                            >
                                <AlertTriangle className="h-4 w-4" strokeWidth={1.75} />
                            </span>
                            <div className="space-y-1.5">
                                <AlertDialogTitle>Discard unsaved changes?</AlertDialogTitle>
                                <AlertDialogDescription>
                                    You have unsaved changes in{' '}
                                    <span className="font-medium text-ink">
                                        {confirmLayer?.title}
                                    </span>
                                    . Close anyway or save before closing?
                                </AlertDialogDescription>
                            </div>
                        </div>
                    </AlertDialogHeader>
                    <AlertDialogFooter className="sm:justify-between">
                        <button
                            type="button"
                            disabled={savingAndClosing}
                            onClick={() => {
                                if (confirmLayer) forcePopLayer(confirmLayer.id);
                            }}
                            className="inline-flex h-[var(--input-height)] items-center justify-center rounded-md px-3 text-sm font-medium text-danger transition-colors hover:bg-danger-soft cursor-pointer"
                        >
                            Discard Changes
                        </button>
                        <div className="flex flex-col-reverse gap-2 sm:flex-row">
                            <AlertDialogCancel disabled={savingAndClosing}>
                                Keep Editing
                            </AlertDialogCancel>
                            {confirmLayer?.onRequestSave && (
                                <AlertDialogAction
                                    disabled={savingAndClosing}
                                    onClick={(e) => {
                                        e.preventDefault();
                                        void handleSaveAndClose();
                                    }}
                                    className="gap-2"
                                >
                                    <span>Save &amp; Close</span>
                                    <Kbd className="border-on-accent/25 bg-on-accent/15 text-on-accent">
                                        ⌘S
                                    </Kbd>
                                </AlertDialogAction>
                            )}
                        </div>
                    </AlertDialogFooter>
                </AlertDialogContent>
            </AlertDialog>
        </SlideoutStackContext.Provider>
    );
}

export function useSlideoutStack(): SlideoutStackContextValue {
    const ctx = React.useContext(SlideoutStackContext);
    if (!ctx) {
        throw new Error('useSlideoutStack must be used within a SlideoutStackProvider');
    }
    return ctx;
}

export function useOptionalSlideoutStack(): SlideoutStackContextValue | null {
    return React.useContext(SlideoutStackContext);
}
