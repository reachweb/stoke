import * as React from 'react';
import {
    AlertTriangle,
    ArrowUpRight,
    FileText,
    Globe2,
    Image as ImageIcon,
    ListTree,
    Loader2,
    RotateCcw,
    Tag,
    Trash2,
} from 'lucide-react';
import { toast } from 'sonner';
import { StatusChip } from '@/components/studio/StatusChip';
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
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Kbd } from '@/components/ui/kbd';
import { Label } from '@/components/ui/label';
import { useSaveScope } from '@/hooks/useHotkeys';
import { buildJsonHeaders, cpFetch, resolveCpPrefixFromDom } from '@/lib/csrf';
import {
    clampFocalPoint,
    DEFAULT_FOCAL_POINT_PERCENT,
    focalToObjectPosition,
    formatFocalLabel,
    pointerToFocalPercent,
} from '@/lib/focalPoint';
import { cn } from '@/lib/utils';
import type { AssetBacklink, AssetItemDto, FocalPointPercent } from '@/types/media';

const CROP_PREVIEWS = [
    { id: '16:9', ratioLabel: '16:9', title: 'Article card', aspectClass: 'aspect-video' },
    { id: '1:1', ratioLabel: '1:1', title: 'Byline', aspectClass: 'aspect-square' },
    { id: '4:5', ratioLabel: '4:5', title: 'Social', aspectClass: 'aspect-[4/5]' },
] as const;

function backlinkIcon(kind: string) {
    switch (kind) {
        case 'global':
            return Globe2;
        case 'navigation':
            return ListTree;
        case 'term':
            return Tag;
        default:
            return FileText;
    }
}

export interface FocalPointEditorProps {
    asset: AssetItemDto;
    /** Optional slideout layer ID for LIFO `Cmd+S` scope registration. */
    layerId?: string;
    /** Slideout depth (`0..=2`), determining `Cmd+S` priority (`10 + depth`). */
    depth?: number;
    canEdit?: boolean;
    canDelete?: boolean;
    /** Notifies parent SlideoutDrawer of dirty state for unsaved-changes guard. */
    onDirtyChange?: (isDirty: boolean, count?: number) => void;
    /** Registers async save handler with parent SlideoutDrawer ("Save & Close"). */
    onRegisterSaveHandler?: (fn: (() => Promise<boolean>) | undefined) => void;
    /** Called after successful `PUT /cp/assets/meta` with updated asset DTO. */
    onSaved?: (updated: AssetItemDto) => void;
    /** Called after successful `DELETE /cp/assets`. */
    onDeleted?: (deletedPath: string) => void;
    onCancel: () => void;
    metaEndpoint?: string;
    deleteEndpoint?: string;
}

/**
 * Interactive Focal Point & Asset Metadata Editor (`T4.10`, Paraframe `frame:su27jj6i0z`).
 *
 * Designed to render inside a Craft 5-style `SlideoutDrawer`:
 * - Click or drag the Coral crosshair over the image (or nudge via keyboard arrow keys)
 * - Live focal-cropped 16:9 (Article card), 1:1 (Byline), and 4:5 (Social) preview frames
 * - Alt text (with live char counter), Caption, and Credit inputs persisted to `.meta/*.yaml`
 * - "Used in N entries" backlink list with status chips + safe 480px delete confirmation dialog
 * - `Cmd+S` save scope registration (`priority: 10 + depth`)
 */
export function FocalPointEditor({
    asset,
    layerId = `focal-${asset.path}`,
    depth = 0,
    canEdit = true,
    canDelete = true,
    onDirtyChange,
    onRegisterSaveHandler,
    onSaved,
    onDeleted,
    onCancel,
    metaEndpoint = `${resolveCpPrefixFromDom()}/assets/meta`,
    deleteEndpoint = `${resolveCpPrefixFromDom()}/assets`,
}: FocalPointEditorProps) {
    const initialFocal = React.useMemo(
        () => clampFocalPoint(asset.focalPoint ?? DEFAULT_FOCAL_POINT_PERCENT),
        [asset.focalPoint],
    );
    const [focal, setFocal] = React.useState<FocalPointPercent>(initialFocal);
    const [alt, setAlt] = React.useState<string>(asset.alt ?? '');
    const [caption, setCaption] = React.useState<string>(asset.caption ?? '');
    const [credit, setCredit] = React.useState<string>(asset.credit ?? '');
    const [saving, setSaving] = React.useState(false);
    const [dragging, setDragging] = React.useState(false);
    const [deleteDialogOpen, setDeleteDialogOpen] = React.useState(false);
    const [deleting, setDeleting] = React.useState(false);
    const [backlinks, setBacklinks] = React.useState<AssetBacklink[]>(asset.backlinks ?? []);

    const canvasRef = React.useRef<HTMLDivElement | null>(null);
    const savedBaselineRef = React.useRef({
        focal: initialFocal,
        alt: asset.alt ?? '',
        caption: asset.caption ?? '',
        credit: asset.credit ?? '',
    });

    React.useEffect(() => {
        const nextFocal = clampFocalPoint(asset.focalPoint ?? DEFAULT_FOCAL_POINT_PERCENT);
        setFocal(nextFocal);
        setAlt(asset.alt ?? '');
        setCaption(asset.caption ?? '');
        setCredit(asset.credit ?? '');
        setBacklinks(asset.backlinks ?? []);
        savedBaselineRef.current = {
            focal: nextFocal,
            alt: asset.alt ?? '',
            caption: asset.caption ?? '',
            credit: asset.credit ?? '',
        };
    }, [asset.path, asset.alt, asset.caption, asset.credit, asset.focalPoint, asset.backlinks]);

    const dirtyCount = React.useMemo(() => {
        const base = savedBaselineRef.current;
        let count = 0;
        if (Math.abs(focal.x - base.focal.x) >= 0.05 || Math.abs(focal.y - base.focal.y) >= 0.05) {
            count += 1;
        }
        if (alt.trim() !== base.alt.trim()) count += 1;
        if (caption.trim() !== base.caption.trim()) count += 1;
        if (credit.trim() !== base.credit.trim()) count += 1;
        return count;
    }, [alt, caption, credit, focal.x, focal.y]);

    const isDirty = dirtyCount > 0;

    const onDirtyChangeRef = React.useRef(onDirtyChange);
    onDirtyChangeRef.current = onDirtyChange;
    const onRegisterSaveHandlerRef = React.useRef(onRegisterSaveHandler);
    onRegisterSaveHandlerRef.current = onRegisterSaveHandler;
    const onSavedRef = React.useRef(onSaved);
    onSavedRef.current = onSaved;
    const onDeletedRef = React.useRef(onDeleted);
    onDeletedRef.current = onDeleted;

    React.useEffect(() => {
        onDirtyChangeRef.current?.(isDirty, dirtyCount);
    }, [dirtyCount, isDirty]);

    const updateFocalFromPointer = React.useCallback((clientX: number, clientY: number) => {
        const el = canvasRef.current;
        if (!el) return;
        const rect = el.getBoundingClientRect();
        setFocal(pointerToFocalPercent(clientX, clientY, rect));
    }, []);

    const handlePointerDown = (event: React.PointerEvent<HTMLDivElement>) => {
        if (!canEdit || saving) return;
        event.preventDefault();
        if (typeof event.currentTarget.setPointerCapture === 'function') {
            try {
                event.currentTarget.setPointerCapture(event.pointerId);
            } catch {
                // Ignore synthetic pointer events in JSDOM tests.
            }
        }
        setDragging(true);
        updateFocalFromPointer(event.clientX, event.clientY);
    };

    const handlePointerMove = (event: React.PointerEvent<HTMLDivElement>) => {
        if (!dragging || !canEdit || saving) return;
        updateFocalFromPointer(event.clientX, event.clientY);
    };

    const handlePointerUp = (event: React.PointerEvent<HTMLDivElement>) => {
        if (!dragging) return;
        setDragging(false);
        if (typeof event.currentTarget.releasePointerCapture === 'function') {
            try {
                event.currentTarget.releasePointerCapture(event.pointerId);
            } catch {
                // Ignore synthetic events.
            }
        }
    };

    const handleCanvasKeyDown = (event: React.KeyboardEvent<HTMLDivElement>) => {
        if (!canEdit || saving) return;
        const step = event.shiftKey ? 10 : 2;
        if (event.key === 'ArrowLeft') {
            event.preventDefault();
            setFocal((prev) => clampFocalPoint({ x: prev.x - step, y: prev.y }));
        } else if (event.key === 'ArrowRight') {
            event.preventDefault();
            setFocal((prev) => clampFocalPoint({ x: prev.x + step, y: prev.y }));
        } else if (event.key === 'ArrowUp') {
            event.preventDefault();
            setFocal((prev) => clampFocalPoint({ x: prev.x, y: prev.y - step }));
        } else if (event.key === 'ArrowDown') {
            event.preventDefault();
            setFocal((prev) => clampFocalPoint({ x: prev.x, y: prev.y + step }));
        } else if (event.key === 'Home' || event.key === '0') {
            event.preventDefault();
            setFocal({ ...DEFAULT_FOCAL_POINT_PERCENT });
        }
    };

    const submitSave = React.useCallback(async (): Promise<boolean> => {
        if (!canEdit || saving) return false;
        setSaving(true);
        try {
            const safeFocal = clampFocalPoint(focal);
            const resp = await cpFetch(metaEndpoint, {
                method: 'PUT',
                credentials: 'same-origin',
                headers: buildJsonHeaders(),
                body: JSON.stringify({
                    path: asset.path,
                    alt,
                    caption,
                    credit,
                    focalPoint: safeFocal,
                }),
            });
            const body = (await resp.json().catch(() => ({}))) as {
                ok?: boolean;
                asset?: AssetItemDto;
                message?: string;
            };
            if (!resp.ok || !body.asset) {
                toast.error(body.message || `Failed to save asset details (${resp.status}).`);
                return false;
            }
            savedBaselineRef.current = {
                focal: clampFocalPoint(body.asset.focalPoint),
                alt: body.asset.alt ?? '',
                caption: body.asset.caption ?? '',
                credit: body.asset.credit ?? '',
            };
            setFocal(savedBaselineRef.current.focal);
            setAlt(savedBaselineRef.current.alt);
            setCaption(savedBaselineRef.current.caption);
            setCredit(savedBaselineRef.current.credit);
            setBacklinks(body.asset.backlinks ?? []);
            onDirtyChangeRef.current?.(false, 0);
            toast.success(body.message || 'Asset details saved.');
            onSavedRef.current?.(body.asset);
            return true;
        } catch {
            toast.error('Network error while saving asset details.');
            return false;
        } finally {
            setSaving(false);
        }
    }, [alt, asset.path, canEdit, caption, credit, focal, metaEndpoint, saving]);

    React.useEffect(() => {
        onRegisterSaveHandlerRef.current?.(submitSave);
        return () => onRegisterSaveHandlerRef.current?.(undefined);
    }, [submitSave]);

    useSaveScope({
        scopeId: layerId,
        priority: 10 + depth,
        isDirty,
        isSaving: saving,
        enabled: canEdit,
        onSave: async () => {
            await submitSave();
        },
    });

    const handleConfirmDelete = async () => {
        if (!canDelete || deleting) return;
        setDeleting(true);
        try {
            const resp = await cpFetch(deleteEndpoint, {
                method: 'DELETE',
                credentials: 'same-origin',
                headers: buildJsonHeaders(),
                body: JSON.stringify({
                    path: asset.path,
                    force: true,
                }),
            });
            const body = (await resp.json().catch(() => ({}))) as {
                ok?: boolean;
                message?: string;
                backlinks?: AssetBacklink[];
            };
            if (!resp.ok) {
                if (body.backlinks) {
                    setBacklinks(body.backlinks);
                }
                toast.error(body.message || `Failed to delete asset (${resp.status}).`);
                return;
            }
            setDeleteDialogOpen(false);
            toast.success('Asset deleted.');
            onDirtyChangeRef.current?.(false, 0);
            onDeletedRef.current?.(asset.path);
        } catch {
            toast.error('Network error while deleting asset.');
        } finally {
            setDeleting(false);
        }
    };

    const previewSrc = asset.previewUrl ?? asset.thumbUrl ?? asset.url;
    const objectPos = focalToObjectPosition(focal);
    const isDefaultFocal =
        Math.abs(focal.x - DEFAULT_FOCAL_POINT_PERCENT.x) < 0.05 &&
        Math.abs(focal.y - DEFAULT_FOCAL_POINT_PERCENT.y) < 0.05;

    return (
        <>
            <div className="flex-1 overflow-y-auto px-6 py-5 space-y-5">
                {/* Interactive Focal Point Canvas + 16:9 / 1:1 / 4:5 Live Crop Previews (`frame:su27jj6i0z`) */}
                {asset.isImage && (
                    <section aria-label="Focal point">
                        <div className="mb-2 flex items-center justify-between gap-2">
                            <Label className="text-[13px] font-medium text-ink">Focal point</Label>
                            {canEdit && !isDefaultFocal && (
                                <button
                                    type="button"
                                    onClick={() => setFocal({ ...DEFAULT_FOCAL_POINT_PERCENT })}
                                    className="inline-flex items-center gap-1 rounded-sm px-1.5 py-0.5 text-xs font-medium text-ink-muted transition-colors hover:bg-subtle hover:text-ink cursor-pointer"
                                >
                                    <RotateCcw className="h-3 w-3" strokeWidth={1.75} aria-hidden="true" />
                                    <span>Reset center</span>
                                </button>
                            )}
                        </div>

                        <div className="grid grid-cols-1 gap-4 sm:grid-cols-[minmax(0,1fr)_200px]">
                            {/* Crosshair Canvas */}
                            <div className="flex items-start justify-center">
                                <div
                                    ref={canvasRef}
                                    role="slider"
                                    tabIndex={canEdit ? 0 : -1}
                                    aria-label="Focal point crosshair"
                                    aria-valuemin={0}
                                    aria-valuemax={100}
                                    aria-valuenow={Math.round(focal.x)}
                                    aria-valuetext={`Horizontal ${Math.round(focal.x)} percent, vertical ${Math.round(focal.y)} percent`}
                                    data-testid="focal-point-canvas"
                                    onPointerDown={handlePointerDown}
                                    onPointerMove={handlePointerMove}
                                    onPointerUp={handlePointerUp}
                                    onPointerCancel={handlePointerUp}
                                    onKeyDown={handleCanvasKeyDown}
                                    className={cn(
                                        'relative w-full overflow-hidden rounded-md border border-border bg-subtle select-none touch-none',
                                        canEdit ? 'cursor-crosshair' : 'cursor-default',
                                        'focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-border-focus',
                                    )}
                                >
                                    {previewSrc ? (
                                        <img
                                            src={previewSrc}
                                            alt={alt || asset.filename}
                                            draggable={false}
                                            className="block max-h-[300px] w-full object-cover"
                                        />
                                    ) : (
                                        <div className="grid h-56 w-full place-items-center text-ink-muted">
                                            <ImageIcon className="h-8 w-8" aria-hidden="true" />
                                        </div>
                                    )}

                                    {/* Crosshair guide lines */}
                                    <div
                                        aria-hidden="true"
                                        style={{ left: `${focal.x}%` }}
                                        className="pointer-events-none absolute inset-y-0 w-px bg-signal/80"
                                    />
                                    <div
                                        aria-hidden="true"
                                        style={{ top: `${focal.y}%` }}
                                        className="pointer-events-none absolute inset-x-0 h-px bg-signal/80"
                                    />

                                    {/* Crosshair circular handle */}
                                    <div
                                        aria-hidden="true"
                                        data-testid="focal-point-handle"
                                        style={{ left: `${focal.x}%`, top: `${focal.y}%` }}
                                        className={cn(
                                            'pointer-events-none absolute h-6 w-6 -translate-x-1/2 -translate-y-1/2 rounded-full border-2 border-surface bg-signal shadow-md transition-transform',
                                            dragging && 'scale-110',
                                        )}
                                    />

                                    {/* Live focus percentage badge */}
                                    <div
                                        data-testid="focal-point-readout"
                                        className="pointer-events-none absolute bottom-2.5 left-2.5 rounded-sm border border-border bg-surface/95 px-2 py-0.5 font-mono text-[11px] font-medium text-ink shadow-sm tabular-nums"
                                    >
                                        focus {formatFocalLabel(focal)}
                                    </div>
                                </div>
                            </div>

                            {/* Live 16:9, 1:1, 4:5 Crop Previews */}
                            <div className="space-y-3">
                                <div>
                                    <div className="mb-1 flex items-baseline gap-1.5 text-[11px]">
                                        <span className="font-mono font-semibold text-ink">
                                            {CROP_PREVIEWS[0].ratioLabel}
                                        </span>
                                        <span className="text-ink-muted">
                                            {CROP_PREVIEWS[0].title}
                                        </span>
                                    </div>
                                    <div className="aspect-video overflow-hidden rounded-sm border border-border bg-subtle">
                                        {previewSrc && (
                                            <img
                                                src={previewSrc}
                                                alt=""
                                                aria-hidden="true"
                                                data-testid="focal-preview-16-9"
                                                style={{ objectPosition: objectPos }}
                                                className="h-full w-full object-cover"
                                            />
                                        )}
                                    </div>
                                </div>

                                <div className="grid grid-cols-2 gap-2.5">
                                    {CROP_PREVIEWS.slice(1).map((crop) => (
                                        <div key={crop.id}>
                                            <div className="mb-1 flex items-baseline gap-1 text-[11px]">
                                                <span className="font-mono font-semibold text-ink">
                                                    {crop.ratioLabel}
                                                </span>
                                                <span className="truncate text-ink-muted">
                                                    {crop.title}
                                                </span>
                                            </div>
                                            <div
                                                className={cn(
                                                    'overflow-hidden rounded-sm border border-border bg-subtle',
                                                    crop.aspectClass,
                                                )}
                                            >
                                                {previewSrc && (
                                                    <img
                                                        src={previewSrc}
                                                        alt=""
                                                        aria-hidden="true"
                                                        data-testid={`focal-preview-${crop.id.replace(':', '-')}`}
                                                        style={{ objectPosition: objectPos }}
                                                        className="h-full w-full object-cover"
                                                    />
                                                )}
                                            </div>
                                        </div>
                                    ))}
                                </div>
                            </div>
                        </div>
                    </section>
                )}

                {/* Alt text, Caption, Credit */}
                <div className="space-y-4">
                    <div className="space-y-1.5">
                        <div className="flex items-center justify-between gap-2">
                            <Label htmlFor={`focal-alt-${layerId}`}>Alt text</Label>
                            <span className="font-mono text-[11px] text-ink-muted tabular-nums">
                                {alt.length} / 125
                            </span>
                        </div>
                        <Input
                            id={`focal-alt-${layerId}`}
                            value={alt}
                            disabled={!canEdit || saving}
                            onChange={(e) => setAlt(e.target.value)}
                            placeholder="Describe what's in the image for screen readers"
                        />
                    </div>

                    <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                        <div className="space-y-1.5">
                            <Label htmlFor={`focal-caption-${layerId}`}>Caption</Label>
                            <Input
                                id={`focal-caption-${layerId}`}
                                value={caption}
                                disabled={!canEdit || saving}
                                onChange={(e) => setCaption(e.target.value)}
                                placeholder="Optional caption"
                            />
                        </div>

                        <div className="space-y-1.5">
                            <Label htmlFor={`focal-credit-${layerId}`}>Credit</Label>
                            <Input
                                id={`focal-credit-${layerId}`}
                                value={credit}
                                disabled={!canEdit || saving}
                                onChange={(e) => setCredit(e.target.value)}
                                placeholder="Photo credit or source"
                            />
                        </div>
                    </div>
                </div>

                {/* Used in N entries (`frame:su27jj6i0z`) */}
                <section aria-label="Asset references" className="space-y-2">
                    <div className="text-[13px] font-medium text-ink">
                        Used in {backlinks.length}{' '}
                        {backlinks.length === 1 ? 'entry' : 'entries'}
                    </div>
                    {backlinks.length > 0 ? (
                        <ul className="divide-y divide-border-row overflow-hidden rounded-md border border-border bg-surface">
                            {backlinks.map((ref) => {
                                const Icon = backlinkIcon(ref.kind);
                                return (
                                    <li
                                        key={ref.id}
                                        className="flex min-h-[38px] items-center justify-between gap-3 px-3 py-2 text-[13px]"
                                    >
                                        <div className="flex min-w-0 items-center gap-2">
                                            <Icon
                                                className="h-3.5 w-3.5 shrink-0 text-ink-muted"
                                                strokeWidth={1.75}
                                                aria-hidden="true"
                                            />
                                            {ref.url ? (
                                                <a
                                                    href={ref.url}
                                                    className="truncate font-medium text-ink underline decoration-border-strong underline-offset-2 transition-colors hover:decoration-signal-strong"
                                                >
                                                    {ref.title}
                                                </a>
                                            ) : (
                                                <span className="truncate font-medium text-ink">
                                                    {ref.title}
                                                </span>
                                            )}
                                            <span className="shrink-0 text-xs text-ink-muted">
                                                {ref.contextLabel}
                                            </span>
                                        </div>

                                        <div className="flex shrink-0 items-center gap-2">
                                            {ref.status && (
                                                <StatusChip status={ref.status} size="sm" />
                                            )}
                                            {ref.url && (
                                                <a
                                                    href={ref.url}
                                                    aria-label={`Open ${ref.title}`}
                                                    className="text-ink-muted transition-colors hover:text-ink"
                                                >
                                                    <ArrowUpRight
                                                        className="h-3.5 w-3.5"
                                                        strokeWidth={1.75}
                                                        aria-hidden="true"
                                                    />
                                                </a>
                                            )}
                                        </div>
                                    </li>
                                );
                            })}
                        </ul>
                    ) : (
                        <p className="rounded-md border border-dashed border-border px-3 py-2.5 text-xs text-ink-muted">
                            Not referenced by any entries, globals, or navigations yet.
                        </p>
                    )}
                </section>
            </div>

            {/* Sticky Footer (`frame:su27jj6i0z`: Delete left, Cancel + Save right) */}
            <div className="flex shrink-0 items-center justify-between gap-3 border-t border-border bg-surface px-6 py-3.5">
                <div>
                    {canDelete && (
                        <button
                            type="button"
                            disabled={saving || deleting}
                            onClick={() => setDeleteDialogOpen(true)}
                            className="inline-flex h-[var(--input-height)] items-center gap-1.5 rounded-md px-2.5 text-sm font-medium text-danger transition-colors hover:bg-danger-soft cursor-pointer"
                        >
                            <Trash2 className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />
                            <span>Delete</span>
                        </button>
                    )}
                </div>

                <div className="flex items-center gap-2.5">
                    {isDirty && (
                        <span className="hidden items-center gap-1.5 text-xs text-ink-muted sm:inline-flex tabular-nums">
                            <span className="h-1.5 w-1.5 rounded-full bg-signal" aria-hidden="true" />
                            <span>
                                {dirtyCount} unsaved {dirtyCount === 1 ? 'change' : 'changes'}
                            </span>
                        </span>
                    )}
                    <Button
                        type="button"
                        variant="secondary"
                        disabled={saving}
                        onClick={onCancel}
                    >
                        Cancel
                    </Button>
                    {canEdit && (
                        <Button
                            type="button"
                            disabled={saving}
                            onClick={() => {
                                void submitSave();
                            }}
                            className="gap-2"
                        >
                            {saving ? (
                                <>
                                    <Loader2 className="h-3.5 w-3.5 animate-spin" aria-hidden="true" />
                                    <span>Saving…</span>
                                </>
                            ) : (
                                <>
                                    <span>Save</span>
                                    <Kbd className="border-on-accent/25 bg-on-accent/15 text-on-accent">
                                        ⌘S
                                    </Kbd>
                                </>
                            )}
                        </Button>
                    )}
                </div>
            </div>

            {/* 480px no-blur Delete Confirmation Dialog with Backlink Warning (`z-[120]`) */}
            <AlertDialog open={deleteDialogOpen} onOpenChange={setDeleteDialogOpen}>
                <AlertDialogContent>
                    <AlertDialogHeader>
                        <div className="flex items-start gap-3.5">
                            <span
                                className="grid h-9 w-9 shrink-0 place-items-center rounded-md border border-danger-border bg-danger-soft text-danger"
                                aria-hidden="true"
                            >
                                <AlertTriangle className="h-4 w-4" strokeWidth={1.75} />
                            </span>
                            <div className="space-y-1.5">
                                <AlertDialogTitle>Delete {asset.filename}?</AlertDialogTitle>
                                <AlertDialogDescription>
                                    {backlinks.length > 0 ? (
                                        <>
                                            This asset is still referenced in{' '}
                                            <span className="font-medium text-ink">
                                                {backlinks.length}{' '}
                                                {backlinks.length === 1 ? 'place' : 'places'}
                                            </span>
                                            . Deleting it will break image references in those items.
                                        </>
                                    ) : (
                                        <>
                                            This permanently removes{' '}
                                            <span className="font-mono text-xs text-ink">
                                                {asset.path}
                                            </span>{' '}
                                            and its metadata sidecar from disk.
                                        </>
                                    )}
                                </AlertDialogDescription>
                            </div>
                        </div>
                    </AlertDialogHeader>

                    {backlinks.length > 0 && (
                        <ul className="max-h-36 divide-y divide-border-row overflow-y-auto rounded-md border border-warning-border bg-warning-soft/50 text-xs">
                            {backlinks.map((ref) => (
                                <li
                                    key={ref.id}
                                    className="flex items-center justify-between gap-2 px-3 py-2"
                                >
                                    <span className="truncate font-medium text-ink">
                                        {ref.title}
                                    </span>
                                    <span className="shrink-0 text-ink-muted">
                                        {ref.contextLabel}
                                    </span>
                                </li>
                            ))}
                        </ul>
                    )}

                    <AlertDialogFooter>
                        <AlertDialogCancel disabled={deleting}>Cancel</AlertDialogCancel>
                        <AlertDialogAction
                            variant="destructive"
                            disabled={deleting}
                            onClick={(e) => {
                                e.preventDefault();
                                void handleConfirmDelete();
                            }}
                        >
                            {deleting ? 'Deleting…' : 'Delete asset'}
                        </AlertDialogAction>
                    </AlertDialogFooter>
                </AlertDialogContent>
            </AlertDialog>
        </>
    );
}
