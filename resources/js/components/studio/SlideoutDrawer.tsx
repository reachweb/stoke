import * as React from 'react';
import * as DialogPrimitive from '@radix-ui/react-dialog';
import {
    ArrowLeft,
    ChevronRight,
    CornerUpLeft,
    Loader2,
    Maximize2,
    X,
} from 'lucide-react';
import { useForm as useRhfForm } from 'react-hook-form';
import { toast } from 'sonner';
import { BlueprintForm } from '@/components/fields/BlueprintForm';
import type { FieldRenderContext } from '@/components/fields/types';
import {
    MAX_SLIDEOUT_DEPTH,
    useSlideoutStack,
    type SlideoutLayer,
} from '@/components/studio/SlideoutStackContext';
import {
    isFloatingOverlayTarget,
    StudioPortalProvider,
} from '@/components/studio/StudioPortalContext';
import { Button } from '@/components/ui/button';
import { useSaveScope } from '@/hooks/useHotkeys';
import {
    applyServerErrorsToForm,
    createBlueprintAjvResolver,
} from '@/lib/blueprintResolver';
import { buildJsonHeaders, cpFetch } from '@/lib/csrf';
import { cn } from '@/lib/utils';
import type {
    ElementSummary,
    EntryEditorPayload,
    EntryFormValues,
    ResolvedFieldDef,
} from '@/types/blueprint';
import type { AssetItemDto } from '@/types/media';

const LAYER_SHIFT_PX = 24;

function EntrySlideoutBody({
    layer,
    depth,
    onClose,
    onSaved,
}: {
    layer: SlideoutLayer;
    depth: number;
    onClose: () => void;
    onSaved?: (summary: ElementSummary) => void;
}) {
    const { updateLayer, openEntrySlideout } = useSlideoutStack();
    const [loading, setLoading] = React.useState(true);
    const [loadError, setLoadError] = React.useState<string | null>(null);
    const [payload, setPayload] = React.useState<EntryEditorPayload | null>(null);
    const [saving, setSaving] = React.useState(false);
    const [etag, setEtag] = React.useState<string | null>(null);
    const [entriesByRef, setEntriesByRef] = React.useState<Record<string, ElementSummary>>({});
    const [termsByRef, setTermsByRef] = React.useState<
        Record<string, EntryEditorPayload['hydratedRelations']['terms'][string]>
    >({});
    const [assetsByPath, setAssetsByPath] = React.useState<Record<string, AssetItemDto>>({});

    const allFields = React.useMemo<ResolvedFieldDef[]>(
        () => payload?.blueprint.sections.flatMap((s) => s.fields) ?? [],
        [payload],
    );

    const resolver = React.useMemo(() => {
        if (!payload) return undefined;
        return createBlueprintAjvResolver<EntryFormValues>(allFields, payload.jsonSchema, {
            validateSlug: false,
        });
    }, [allFields, payload]);

    const form = useRhfForm<EntryFormValues>({
        resolver,
        defaultValues: {
            slug: '',
            status: 'draft',
            publishedAt: null,
            blueprint: '',
            site: 'default',
            originId: null,
            data: {},
            bodyMarkdown: '',
        },
        shouldUnregister: false,
        mode: 'onSubmit',
        reValidateMode: 'onChange',
    });

    const resetForm = form.reset;

    React.useEffect(() => {
        if (!layer.jsonUrl) return;
        const controller = new AbortController();
        setLoading(true);
        setLoadError(null);

        fetch(layer.jsonUrl, {
            credentials: 'same-origin',
            headers: {
                Accept: 'application/json',
                'X-Requested-With': 'XMLHttpRequest',
            },
            signal: controller.signal,
        })
            .then(async (resp) => {
                if (!resp.ok) {
                    const body = (await resp.json().catch(() => ({}))) as { message?: string };
                    throw new Error(body.message || `Failed to load entry (${resp.status}).`);
                }
                return (await resp.json()) as EntryEditorPayload;
            })
            .then((data) => {
                resetForm({
                    slug: data.entry.slug,
                    status: data.entry.status,
                    publishedAt: data.entry.publishedAt ?? null,
                    blueprint: data.entry.blueprint,
                    site: data.entry.site,
                    originId: data.entry.originId ?? null,
                    data: { ...(data.entry.data ?? {}) },
                    bodyMarkdown: data.entry.bodyMarkdown ?? '',
                });
                setPayload(data);
                setEtag(data.entry.etag ?? null);
                setEntriesByRef(data.hydratedRelations?.entries ?? {});
                setTermsByRef(data.hydratedRelations?.terms ?? {});
                setAssetsByPath(data.hydratedRelations?.assets ?? {});
                const titleValue =
                    (typeof data.entry.data.title === 'string' && data.entry.data.title.trim()) ||
                    (typeof data.entry.data.name === 'string' && data.entry.data.name.trim()) ||
                    data.entry.slug;
                updateLayer(layer.id, {
                    title: `Edit ${data.blueprint.title} · ${titleValue}`,
                    subtitle: data.entry.sourcePath,
                });
            })
            .catch((err: unknown) => {
                if (err instanceof DOMException && err.name === 'AbortError') return;
                setLoadError(err instanceof Error ? err.message : 'Failed to load entry.');
            })
            .finally(() => {
                setLoading(false);
            });

        return () => controller.abort();
    }, [layer.id, layer.jsonUrl, resetForm, updateLayer]);

    const isDirty = form.formState.isDirty;
    const dirtyDataFields = form.formState.dirtyFields.data;
    const dirtyCount = React.useMemo(() => {
        if (!isDirty) return 0;
        const countKeys = (obj: unknown): number => {
            if (!obj || typeof obj !== 'object') return obj ? 1 : 0;
            return Object.values(obj as Record<string, unknown>).reduce<number>(
                (sum, v) => sum + countKeys(v),
                0,
            );
        };
        return Math.max(1, countKeys(dirtyDataFields));
    }, [dirtyDataFields, isDirty]);

    const submitSave = React.useCallback(async (): Promise<boolean> => {
        if (!payload || !layer.jsonUrl || saving) return false;
        if (typeof window !== 'undefined') {
            window.dispatchEvent(new CustomEvent('stoke:flush-editors'));
        }
        let succeeded = false;

        await form.handleSubmit(async (validValues) => {
            setSaving(true);
            try {
                const resp = await cpFetch(layer.jsonUrl!, {
                    method: 'PUT',
                    credentials: 'same-origin',
                    headers: buildJsonHeaders(),
                    body: JSON.stringify({
                        slug: validValues.slug || payload.entry.slug,
                        status: validValues.status || payload.entry.status,
                        publishedAt: validValues.publishedAt,
                        blueprint: validValues.blueprint || payload.entry.blueprint,
                        site: validValues.site || payload.entry.site,
                        originId: validValues.originId,
                        data: validValues.data,
                        bodyMarkdown: validValues.bodyMarkdown,
                        expectedEtag: etag,
                    }),
                });
                const body = (await resp.json().catch(() => ({}))) as {
                    ok?: boolean;
                    etag?: string;
                    summary?: ElementSummary;
                    message?: string;
                    errors?: Record<string, string | string[]>;
                };

                if (resp.status === 422 && body.errors) {
                    const { count } = applyServerErrorsToForm(body.errors, form.setError);
                    toast.error(`${count} ${count === 1 ? 'field needs' : 'fields need'} attention.`);
                    succeeded = false;
                    return;
                }

                if (!resp.ok) {
                    toast.error(body.message || `Save failed (${resp.status}).`);
                    succeeded = false;
                    return;
                }

                if (body.etag) {
                    setEtag(body.etag);
                }
                form.reset(validValues, { keepErrors: false, keepDirty: false });
                toast.success(body.message || 'Changes saved.');
                if (body.summary && onSaved) {
                    onSaved(body.summary);
                }
                succeeded = true;
            } catch {
                toast.error('Network error while saving entry.');
                succeeded = false;
            } finally {
                setSaving(false);
            }
        })();

        return succeeded;
    }, [etag, form, layer.jsonUrl, onSaved, payload, saving]);

    React.useEffect(() => {
        updateLayer(layer.id, {
            isDirty,
            dirtyCount,
            onRequestSave: submitSave,
        });
    }, [dirtyCount, isDirty, layer.id, submitSave, updateLayer]);

    // Register Slideout save scope at priority `10 + depth` (`R4.1 §5.4`).
    useSaveScope({
        scopeId: layer.id,
        priority: 10 + depth,
        isDirty,
        isSaving: saving,
        enabled: Boolean(payload),
        onSave: async () => {
            const ok = await submitSave();
            if (ok) {
                onClose();
            }
        },
    });

    const fieldContext = React.useMemo<FieldRenderContext>(
        () => ({
            site: payload?.entry.site ?? 'default',
            collectionTitle: payload?.collection.title,
            routePattern: payload?.collection.route,
            colorPresets: payload?.colorPresets,
            entriesByRef,
            termsByRef,
            assetsByPath,
            onEntrySummaryUpdated: (summary) => {
                setEntriesByRef((prev) => ({
                    ...prev,
                    [summary.id]: summary,
                    [summary.slug]: summary,
                }));
            },
            onTermSummaryUpdated: (summary) => {
                setTermsByRef((prev) => ({
                    ...prev,
                    [summary.slug]: summary,
                    [summary.id]: summary,
                }));
            },
            onAssetSummaryUpdated: (asset) => {
                setAssetsByPath((prev) => ({
                    ...prev,
                    [asset.path]: asset,
                }));
            },
            onOpenEntrySlideout: (summary) => {
                openEntrySlideout({
                    title: `Edit ${summary.blueprintTitle} · ${summary.title}`,
                    parentTitle: payload?.collection.title ?? layer.title,
                    collection: summary.collection,
                    entryId: summary.id,
                    jsonUrl: summary.jsonUrl,
                    editUrl: summary.editUrl,
                    onSaved: (updated) => {
                        setEntriesByRef((prev) => ({
                            ...prev,
                            [updated.id]: updated,
                            [updated.slug]: updated,
                        }));
                    },
                });
            },
        }),
        [assetsByPath, entriesByRef, layer.title, openEntrySlideout, payload, termsByRef],
    );

    if (loading) {
        return (
            <div className="flex flex-1 items-center justify-center gap-2 py-16 text-sm text-ink-muted">
                <Loader2 className="h-4 w-4 animate-spin text-signal-strong" aria-hidden="true" />
                <span>Loading entry…</span>
            </div>
        );
    }

    if (loadError || !payload) {
        return (
            <div className="flex flex-1 flex-col items-center justify-center gap-3 px-6 py-16 text-center">
                <p className="text-sm font-medium text-danger">
                    {loadError ?? 'Unable to load entry.'}
                </p>
                <Button type="button" variant="secondary" size="sm" onClick={onClose}>
                    Close
                </Button>
            </div>
        );
    }

    const canSave = payload.collection.permissions.canEdit;

    return (
        <>
            <div className="flex-1 overflow-y-auto px-6 py-5">
                <BlueprintForm
                    blueprint={payload.blueprint}
                    form={form}
                    context={fieldContext}
                    placement="all"
                    idPrefix={`slideout-${layer.id}`}
                    disabled={!canSave || saving}
                />
            </div>

            {/* Sticky Slideout Footer (`frame:0p7l0g5tgw`: Coral dot + unsaved count + Cancel + Save & Close) */}
            <div className="flex shrink-0 items-center justify-end gap-3 border-t border-border bg-surface px-6 py-3.5">
                {isDirty && (
                    <div className="mr-auto flex items-center gap-1.5 text-xs text-ink-muted tabular-nums">
                        <span
                            className="h-1.5 w-1.5 rounded-full bg-signal"
                            aria-hidden="true"
                        />
                        <span>
                            {dirtyCount} unsaved {dirtyCount === 1 ? 'change' : 'changes'}
                        </span>
                    </div>
                )}
                <Button
                    type="button"
                    variant="secondary"
                    disabled={saving}
                    onClick={onClose}
                >
                    Cancel
                </Button>
                {canSave && (
                    <Button
                        type="button"
                        disabled={saving}
                        onClick={async () => {
                            const ok = await submitSave();
                            if (ok) onClose();
                        }}
                    >
                        {saving ? 'Saving…' : 'Save & Close'}
                    </Button>
                )}
            </div>
        </>
    );
}

/**
 * Single stacked SlideoutDrawer panel implementing `R4.1 §2.2 & §5.2` and Paraframe
 * `frame:0p7l0g5tgw` (Author slideout, dark) & `frame:e4tn6n57td` (stacked slideouts):
 * - Z-index ladder: backdrop `50 + d*20`, panel `51 + d*20`, inner `StudioPortalProvider` `55 + d*20`
 * - Underlying layers remain mounted, shift left by `(stackLen - 1 - d) * 24px`, dim, and set `inert`
 * - Outside-interaction guards preserve nested floating menus (`data-stoke-floating-overlay`)
 * - `Escape` calls `requestClose(layer.id)` (opening unsaved-changes `AlertDialog` if dirty)
 */
export function SlideoutDrawer({
    layer,
    depth,
    totalLayers,
    breadcrumbTrail,
}: {
    layer: SlideoutLayer;
    depth: number;
    totalLayers: number;
    breadcrumbTrail: string[];
}) {
    const { requestClose, forcePopLayer, updateLayer } = useSlideoutStack();
    const [portalContainer, setPortalContainer] = React.useState<HTMLDivElement | null>(null);
    const panelRef = React.useRef<HTMLDivElement | null>(null);

    const isTopmost = depth === totalLayers - 1;
    const levelsBehind = totalLayers - 1 - depth;
    const shiftPx = levelsBehind * LAYER_SHIFT_PX;

    // Set `inert` on underlying slideout panels so Tab focus stays strictly in the active top layer.
    React.useEffect(() => {
        const el = panelRef.current;
        if (!el) return;
        if (!isTopmost) {
            el.setAttribute('inert', '');
        } else {
            el.removeAttribute('inert');
        }
    }, [isTopmost]);

    const handleCustomSetDirty = React.useCallback(
        (dirty: boolean, count?: number) => {
            updateLayer(layer.id, { isDirty: dirty, dirtyCount: count });
        },
        [layer.id, updateLayer],
    );
    const handleCustomRegisterSave = React.useCallback(
        (fn: (() => Promise<boolean>) | undefined) => {
            updateLayer(layer.id, { onRequestSave: fn });
        },
        [layer.id, updateLayer],
    );
    const handleCustomClose = React.useCallback(() => {
        requestClose(layer.id);
    }, [layer.id, requestClose]);

    const backdropZ = 50 + depth * 20;
    const panelZ = 51 + depth * 20;
    const floatingZ = 55 + depth * 20;

    return (
        <DialogPrimitive.Root
            open
            modal={isTopmost}
            onOpenChange={(open) => {
                if (!open && isTopmost) {
                    requestClose(layer.id);
                }
            }}
        >
            <DialogPrimitive.Portal>
                <DialogPrimitive.Overlay
                    style={{ zIndex: backdropZ }}
                    className="fixed inset-0 bg-scrim-light transition-opacity"
                />
                <DialogPrimitive.Content
                    ref={panelRef}
                    style={{
                        zIndex: panelZ,
                        transform: shiftPx > 0 ? `translateX(-${shiftPx}px)` : undefined,
                    }}
                    onEscapeKeyDown={(event) => {
                        event.preventDefault();
                        // Respect Tiers 1–2 of the 4-tier Escape chain (`R4.1 §2.2 Rule 4`):
                        // never dismiss the Slideout while an active Aesop Slash menu or Link popover
                        // is mounted inside this layer's local portal.
                        if (
                            portalContainer?.querySelector(
                                '[data-testid="aesop-slash-menu"], [data-testid="aesop-link-popover"]',
                            )
                        ) {
                            return;
                        }
                        if (isTopmost) {
                            requestClose(layer.id);
                        }
                    }}
                    onPointerDownOutside={(event) => {
                        if (!isTopmost || isFloatingOverlayTarget(event)) {
                            event.preventDefault();
                            return;
                        }
                        event.preventDefault();
                        requestClose(layer.id);
                    }}
                    onInteractOutside={(event) => {
                        if (!isTopmost || isFloatingOverlayTarget(event)) {
                            event.preventDefault();
                            return;
                        }
                        event.preventDefault();
                    }}
                    onFocusOutside={(event) => {
                        if (!isTopmost || isFloatingOverlayTarget(event)) {
                            event.preventDefault();
                        }
                    }}
                    className={cn(
                        'fixed inset-y-0 right-0 flex h-full w-full max-w-[672px] flex-col rounded-l-lg border-l border-border bg-surface text-ink shadow-slideout transition-[transform,filter] duration-200 focus-visible:outline-none',
                        !isTopmost && 'brightness-95 dark:brightness-75 pointer-events-none select-none',
                    )}
                >
                    {/* Header (`frame:0p7l0g5tgw` & `frame:e4tn6n57td`) */}
                    <div className="shrink-0 border-b border-border px-6 pb-4 pt-4">
                        <div className="flex items-start justify-between gap-3">
                            <div className="min-w-0 flex-1">
                                {depth === 0 && layer.parentTitle ? (
                                    <div className="mb-2 inline-flex items-center gap-1.5 rounded-sm border border-border bg-subtle px-2 py-0.5 text-[11px] font-medium text-ink-secondary">
                                        <CornerUpLeft className="h-3 w-3 text-ink-muted" aria-hidden="true" />
                                        <span>Opened from: {layer.parentTitle}</span>
                                    </div>
                                ) : breadcrumbTrail.length > 0 ? (
                                    <div className="mb-2 flex flex-wrap items-center gap-1 text-xs text-ink-muted">
                                        {breadcrumbTrail.map((crumb, idx) => (
                                            <React.Fragment key={`${crumb}-${idx}`}>
                                                {idx > 0 && (
                                                    <ChevronRight className="h-3 w-3 shrink-0" aria-hidden="true" />
                                                )}
                                                <span
                                                    className={cn(
                                                        idx === breadcrumbTrail.length - 1 &&
                                                            'font-medium text-ink',
                                                    )}
                                                >
                                                    {crumb}
                                                </span>
                                            </React.Fragment>
                                        ))}
                                        <span className="ml-1.5 rounded-sm border border-border bg-subtle px-1.5 py-0.5 font-mono text-[10px] text-ink-secondary tabular-nums">
                                            {depth + 1} / {Math.max(totalLayers, depth + 1)}
                                        </span>
                                    </div>
                                ) : null}

                                <DialogPrimitive.Title className="truncate text-[17px] font-semibold leading-snug tracking-[-0.01em] text-ink">
                                    {layer.title}
                                </DialogPrimitive.Title>
                                <DialogPrimitive.Description className="mt-0.5 truncate font-mono text-xs text-ink-muted">
                                    {layer.subtitle ??
                                        `Slideout depth ${depth + 1} of ${MAX_SLIDEOUT_DEPTH}`}
                                </DialogPrimitive.Description>
                            </div>

                            <div className="flex shrink-0 items-center gap-1">
                                {depth > 0 && (
                                    <button
                                        type="button"
                                        onClick={() => requestClose(layer.id)}
                                        aria-label="Back to previous slideout"
                                        className="inline-flex h-8 w-8 items-center justify-center rounded-md text-ink-muted transition-colors hover:bg-subtle hover:text-ink cursor-pointer"
                                    >
                                        <ArrowLeft className="h-4 w-4" strokeWidth={1.75} aria-hidden="true" />
                                    </button>
                                )}
                                {layer.editUrl &&
                                    layer.editUrl.startsWith('/') &&
                                    !layer.editUrl.startsWith('//') && (
                                        <a
                                            href={layer.editUrl}
                                            aria-label="Open in full editor"
                                            title="Open in full editor"
                                            className="inline-flex h-8 w-8 items-center justify-center rounded-md text-ink-muted transition-colors hover:bg-subtle hover:text-ink"
                                        >
                                            <Maximize2 className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />
                                        </a>
                                    )}
                                <button
                                    type="button"
                                    onClick={() => requestClose(layer.id)}
                                    aria-label="Close slideout"
                                    className="inline-flex h-8 w-8 items-center justify-center rounded-md text-ink-muted transition-colors hover:bg-subtle hover:text-ink cursor-pointer"
                                >
                                    <X className="h-4 w-4" strokeWidth={1.75} aria-hidden="true" />
                                </button>
                            </div>
                        </div>
                    </div>

                    {/* Body inside local `StudioPortalProvider` (`R4.1 §2.2 Rule 1`) */}
                    <StudioPortalProvider container={portalContainer} floatingZIndex={floatingZ}>
                        {layer.renderContent ? (
                            <div className="flex min-h-0 flex-1 flex-col">
                                {layer.renderContent({
                                    layerId: layer.id,
                                    depth,
                                    setDirty: handleCustomSetDirty,
                                    registerSaveHandler: handleCustomRegisterSave,
                                    close: handleCustomClose,
                                })}
                            </div>
                        ) : (
                            <EntrySlideoutBody
                                layer={layer}
                                depth={depth}
                                onClose={() => forcePopLayer(layer.id)}
                                onSaved={layer.onSaved}
                            />
                        )}
                    </StudioPortalProvider>

                    <div ref={setPortalContainer} data-stoke-portal-root="" />
                </DialogPrimitive.Content>
            </DialogPrimitive.Portal>
        </DialogPrimitive.Root>
    );
}

/**
 * Renders the active stack of `SlideoutDrawer` layers from `SlideoutStackContext`.
 * Mount once inside `SlideoutStackProvider` (e.g., at the bottom of `Entries/Edit.tsx`).
 */
export function SlideoutStackHost({ rootLabel }: { rootLabel?: string }) {
    const { layers } = useSlideoutStack();
    if (layers.length === 0) {
        return null;
    }

    return (
        <>
            {layers.map((layer, depth) => {
                const trail: string[] = [];
                if (rootLabel) trail.push(rootLabel);
                for (let i = 0; i <= depth; i += 1) {
                    const shortTitle = layers[i].title.includes('·')
                        ? layers[i].title.split('·').slice(1).join('·').trim()
                        : layers[i].title;
                    trail.push(shortTitle);
                }
                return (
                    <SlideoutDrawer
                        key={layer.id}
                        layer={layer}
                        depth={depth}
                        totalLayers={layers.length}
                        breadcrumbTrail={trail}
                    />
                );
            })}
        </>
    );
}
