import * as React from 'react';
import { useOptionalPageProps } from '@/lib/optionalPage';
import { AlertTriangle, Image as ImageIcon, Loader2, RotateCcw, X } from 'lucide-react';
import { toast } from 'sonner';
import { FocalCropPreview } from '@/components/media/FocalCropPreview';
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
import { Dialog, DialogContent, DialogDescription, DialogTitle } from '@/components/ui/dialog';
import { Kbd } from '@/components/ui/kbd';
import { useSaveScope } from '@/hooks/useHotkeys';
import { useReturnFocus } from '@/hooks/useReturnFocus';
import { updateAssetMeta } from '@/lib/assetApi';
import { resolveCpPrefixFromDom } from '@/lib/csrf';
import {
    COMMON_FOCAL_SHAPES,
    DEFAULT_FOCAL_POINT_PERCENT,
    clampFocalPoint,
    filterCoverPresets,
    formatFocalLabel,
    pointerToFocalPercent,
    resolveOrientedDimensions,
    type SiteCoverPreset,
} from '@/lib/focalPoint';
import { cn } from '@/lib/utils';
import type { SharedMediaPreset, SharedPageProps } from '@/types/inertia';
import type { AssetItemDto, FocalPointPercent } from '@/types/media';

export interface FocalPointDialogProps {
    open: boolean;
    onOpenChange: (open: boolean) => void;
    asset: AssetItemDto | null;
    /** Optional site media presets override (defaults to `page.props.mediaPresets`). */
    presets?: readonly SharedMediaPreset[];
    canEdit?: boolean;
    /** Called after `PUT /cp/assets/meta` succeeds with the updated asset DTO. */
    onSaved?: (updated: AssetItemDto) => void;
    metaEndpoint?: string;
    /** Explicit opener button for deterministic focus return across browsers/stacks. */
    openerElement?: HTMLElement | null;
    getReturnFocus?: () => HTMLElement | null | undefined;
}

function pairPresets<T>(items: readonly T[]): Array<[T, T | null]> {
    const rows: Array<[T, T | null]> = [];
    for (let i = 0; i < items.length; i += 2) {
        rows.push([items[i], items[i + 1] ?? null]);
    }
    return rows;
}

function clampPreviewFlex(aspect: number): number {
    if (!Number.isFinite(aspect) || aspect <= 0) return 1;
    return Math.max(0.45, Math.min(2.5, aspect));
}

/**
 * Focused Focal Point Dialog (`V2.5`, Paraframe `frame:v759165x9i` desktop & `frame:01dtk1jhhz` mobile).
 *
 * - Displays the entire uncropped image and measures clicks directly against the `<img>` bounds.
 * - Draws live focal-cropped previews via `computeFocalCropRect` (matching server `compute_geometry`).
 * - Populates "Sizes on this site" dynamically from `config/stoke.yaml` cover presets.
 * - Saves strictly `{ path, focalPoint }` to `PUT /cp/assets/meta` so omitted fields stay intact.
 * - Supports arrow keys (2% / Shift 10%), `⌘S` save scope, unsaved-changes guard, and stacked Esc/focus return.
 */
export function FocalPointDialog({
    open,
    onOpenChange,
    asset,
    presets: presetsProp,
    canEdit = true,
    onSaved,
    metaEndpoint = `${resolveCpPrefixFromDom()}/assets/meta`,
    openerElement,
    getReturnFocus,
}: FocalPointDialogProps) {
    const pageProps = useOptionalPageProps<SharedPageProps>();
    const rawPresets = presetsProp ?? pageProps?.mediaPresets;
    const sitePresets = React.useMemo<SiteCoverPreset[]>(
        () => filterCoverPresets(rawPresets),
        [rawPresets],
    );
    const presetRows = React.useMemo(() => pairPresets(sitePresets), [sitePresets]);

    const { setOpener, onCloseAutoFocus } = useReturnFocus(getReturnFocus);
    const imgRef = React.useRef<HTMLImageElement | null>(null);
    const markerRef = React.useRef<HTMLButtonElement | null>(null);

    const initialFocal = React.useMemo(
        () => clampFocalPoint(asset?.focalPoint ?? DEFAULT_FOCAL_POINT_PERCENT),
        [asset?.focalPoint],
    );
    const [focal, setFocal] = React.useState<FocalPointPercent>(initialFocal);
    const [saving, setSaving] = React.useState(false);
    const [dragging, setDragging] = React.useState(false);
    const [confirmDiscardOpen, setConfirmDiscardOpen] = React.useState(false);
    const [naturalDims, setNaturalDims] = React.useState<{ width: number; height: number } | null>(
        null,
    );

    const [baseline, setBaseline] = React.useState<FocalPointPercent>(initialFocal);

    React.useLayoutEffect(() => {
        if (!open) return;
        const active =
            openerElement ??
            (document.activeElement instanceof HTMLElement ? document.activeElement : null);
        setOpener(active);
    }, [open, openerElement, setOpener]);

    React.useEffect(() => {
        if (!open || !asset) return;
        const next = clampFocalPoint(asset.focalPoint ?? DEFAULT_FOCAL_POINT_PERCENT);
        setFocal(next);
        setBaseline(next);
        setNaturalDims(null);
        setConfirmDiscardOpen(false);
        setDragging(false);
    }, [open, asset?.path, asset?.focalPoint?.x, asset?.focalPoint?.y]); // eslint-disable-line react-hooks/exhaustive-deps

    const orientedDims = React.useMemo(
        () =>
            resolveOrientedDimensions(
                asset?.width,
                asset?.height,
                naturalDims?.width,
                naturalDims?.height,
            ),
        [asset?.width, asset?.height, naturalDims?.width, naturalDims?.height],
    );
    const imageAspect = orientedDims.width / Math.max(1, orientedDims.height);

    const isDirty = React.useMemo(() => {
        return Math.abs(focal.x - baseline.x) >= 0.05 || Math.abs(focal.y - baseline.y) >= 0.05;
    }, [baseline.x, baseline.y, focal.x, focal.y]);

    const isCentered =
        Math.abs(focal.x - DEFAULT_FOCAL_POINT_PERCENT.x) < 0.05 &&
        Math.abs(focal.y - DEFAULT_FOCAL_POINT_PERCENT.y) < 0.05;

    const updateFocalFromPointer = React.useCallback((clientX: number, clientY: number) => {
        const imgEl = imgRef.current;
        if (!imgEl) return;
        const rect = imgEl.getBoundingClientRect();
        setFocal(pointerToFocalPercent(clientX, clientY, rect));
    }, []);

    const handleStagePointerDown = (event: React.PointerEvent<HTMLDivElement>) => {
        if (!canEdit || saving) return;
        event.preventDefault();
        markerRef.current?.focus();
        if (typeof event.currentTarget.setPointerCapture === 'function') {
            try {
                event.currentTarget.setPointerCapture(event.pointerId);
            } catch {
                // Synthetic pointer events in JSDOM.
            }
        }
        setDragging(true);
        updateFocalFromPointer(event.clientX, event.clientY);
    };

    const handleStagePointerMove = (event: React.PointerEvent<HTMLDivElement>) => {
        if (!dragging || !canEdit || saving) return;
        updateFocalFromPointer(event.clientX, event.clientY);
    };

    const handleStagePointerUp = (event: React.PointerEvent<HTMLDivElement>) => {
        if (!dragging) return;
        setDragging(false);
        if (typeof event.currentTarget.releasePointerCapture === 'function') {
            try {
                event.currentTarget.releasePointerCapture(event.pointerId);
            } catch {
                // Synthetic pointer events in JSDOM.
            }
        }
    };

    const handleKeyDown = (event: React.KeyboardEvent<HTMLElement>) => {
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
        if (!asset || !canEdit || saving) return false;
        setSaving(true);
        try {
            const safeFocal = clampFocalPoint(focal);
            const res = await updateAssetMeta({
                path: asset.path,
                focalPoint: safeFocal,
                metaUrl: metaEndpoint,
            });
            const savedFocal = clampFocalPoint(res.asset.focalPoint);
            setBaseline(savedFocal);
            setFocal(savedFocal);
            toast.success('Focal point saved.');
            onSaved?.(res.asset);
            onOpenChange(false);
            return true;
        } catch (err) {
            toast.error(err instanceof Error ? err.message : 'Failed to save focal point.');
            return false;
        } finally {
            setSaving(false);
        }
    }, [asset, canEdit, focal, metaEndpoint, onOpenChange, onSaved, saving]);

    useSaveScope({
        scopeId: `focal-dialog-${asset?.path ?? 'none'}`,
        priority: 30,
        isDirty,
        isSaving: saving,
        enabled: open && Boolean(asset) && canEdit && !confirmDiscardOpen,
        onSave: async () => {
            await submitSave();
        },
    });

    const requestClose = React.useCallback(() => {
        if (saving) return;
        if (isDirty) {
            setConfirmDiscardOpen(true);
            return;
        }
        onOpenChange(false);
    }, [isDirty, onOpenChange, saving]);

    if (!open || !asset) {
        return null;
    }

    const previewSrc = asset.previewUrl ?? asset.thumbUrl ?? asset.url;

    return (
        <>
            <Dialog
                open={open}
                onOpenChange={(nextOpen) => {
                    if (!nextOpen) requestClose();
                }}
            >
                <DialogContent
                    data-testid="focal-point-dialog"
                    hideCloseButton
                    overlayClassName="z-[115] bg-scrim-light"
                    floatingZIndex={125}
                    onOpenAutoFocus={(event) => {
                        event.preventDefault();
                        markerRef.current?.focus();
                    }}
                    onCloseAutoFocus={onCloseAutoFocus}
                    onEscapeKeyDown={(event) => {
                        event.preventDefault();
                        event.stopPropagation();
                        requestClose();
                    }}
                    onPointerDownOutside={(event) => {
                        event.preventDefault();
                        requestClose();
                    }}
                    className={cn(
                        'z-[115] flex flex-col gap-0 overflow-hidden bg-surface p-0 text-ink shadow-dialog',
                        // Full screen on phones (`frame:01dtk1jhhz`), centered studio dialog on desktop (`frame:v759165x9i`)
                        'inset-0 left-0 top-0 h-[100dvh] w-screen max-w-none translate-x-0 translate-y-0 rounded-none border-0',
                        'md:inset-auto md:left-1/2 md:top-1/2 md:h-auto md:max-h-[calc(100vh-48px)] md:w-[min(1344px,calc(100vw-48px))] md:-translate-x-1/2 md:-translate-y-1/2 md:rounded-xl md:border md:border-border-strong',
                    )}
                >
                    {/* Header */}
                    <header className="flex h-[52px] shrink-0 items-center gap-2.5 border-b border-border pl-5 pr-2 md:h-14 md:pl-6 md:pr-3.5">
                        <div className="flex min-w-0 flex-1 flex-col md:flex-row md:items-baseline md:gap-2.5">
                            <DialogTitle className="text-[16px] font-semibold leading-snug text-ink">
                                Focal point
                            </DialogTitle>
                            <DialogDescription className="truncate text-[13px] text-ink-muted">
                                {asset.filename}
                            </DialogDescription>
                        </div>
                        <div className="flex shrink-0 items-center gap-1.5">
                            <Kbd className="hidden md:inline-flex">Esc</Kbd>
                            <button
                                type="button"
                                onClick={requestClose}
                                aria-label="Close focal point dialog"
                                className="inline-flex h-11 w-11 items-center justify-center rounded-md text-ink-muted transition-colors hover:bg-subtle hover:text-ink md:h-7 md:w-7 cursor-pointer"
                            >
                                <X className="h-5 w-5 md:h-4 md:w-4" strokeWidth={1.5} aria-hidden="true" />
                            </button>
                        </div>
                    </header>

                    {/* Body: Pinned top stage + scrolling previews on mobile; 2-column studio layout on desktop */}
                    <div className="flex min-h-0 flex-1 flex-col overflow-hidden md:flex-row">
                        {/* Left / Top Stage */}
                        <section
                            aria-label="Focal point editor"
                            className="shrink-0 border-b border-border md:w-[420px] md:border-b-0 md:border-r md:p-6"
                        >
                            <div className="grid h-[280px] place-items-center overflow-hidden bg-subtle md:h-[372px] md:rounded-md">
                                <div
                                    data-testid="focal-point-canvas"
                                    onPointerDown={handleStagePointerDown}
                                    onPointerMove={handleStagePointerMove}
                                    onPointerUp={handleStagePointerUp}
                                    onPointerCancel={handleStagePointerUp}
                                    style={
                                        {
                                            '--focal-ar': String(imageAspect),
                                            aspectRatio: `${orientedDims.width} / ${orientedDims.height}`,
                                        } as React.CSSProperties
                                    }
                                    className={cn(
                                        'relative max-h-[280px] [width:min(100%,calc(280px*var(--focal-ar)))] select-none touch-none md:max-h-[372px] md:[width:min(100%,calc(372px*var(--focal-ar)))]',
                                        canEdit ? 'cursor-crosshair' : 'cursor-default',
                                    )}
                                >
                                    {previewSrc ? (
                                        <img
                                            ref={imgRef}
                                            src={previewSrc}
                                            alt={asset.alt || asset.filename}
                                            draggable={false}
                                            onLoad={(event) => {
                                                const target = event.currentTarget;
                                                if (target.naturalWidth > 0 && target.naturalHeight > 0) {
                                                    setNaturalDims({
                                                        width: target.naturalWidth,
                                                        height: target.naturalHeight,
                                                    });
                                                }
                                            }}
                                            className="pointer-events-none block h-full w-full select-none"
                                        />
                                    ) : (
                                        <div className="grid h-full w-full place-items-center text-ink-muted">
                                            <ImageIcon className="h-8 w-8" aria-hidden="true" />
                                        </div>
                                    )}

                                    {/* Interactive focal point marker (48px touch target on mobile, 32px ring) */}
                                    <button
                                        ref={markerRef}
                                        type="button"
                                        role="slider"
                                        disabled={!canEdit || saving}
                                        aria-label="Focal point"
                                        aria-valuemin={0}
                                        aria-valuemax={100}
                                        aria-valuenow={Math.round(focal.x)}
                                        aria-valuetext={`Horizontal ${Math.round(focal.x)} percent, vertical ${Math.round(focal.y)} percent`}
                                        data-testid="focal-point-handle"
                                        onKeyDown={handleKeyDown}
                                        style={{ left: `${focal.x}%`, top: `${focal.y}%` }}
                                        className={cn(
                                            'absolute h-12 w-12 -translate-x-1/2 -translate-y-1/2 rounded-full border-0 bg-transparent p-0 touch-none md:h-8 md:w-8',
                                            canEdit ? 'cursor-grab active:cursor-grabbing' : 'cursor-default',
                                            'focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-border-focus',
                                            dragging && 'scale-105',
                                        )}
                                    >
                                        <span
                                            aria-hidden="true"
                                            className="pointer-events-none absolute inset-2 rounded-full border-[2.5px] border-white bg-ink/15 shadow-[0_0_0_1.5px_rgb(27_27_31_/_0.6),inset_0_0_0_1px_rgb(27_27_31_/_0.35)] md:inset-0"
                                        />
                                        <span
                                            aria-hidden="true"
                                            className="pointer-events-none absolute left-1/2 top-1/2 h-1.5 w-1.5 -translate-x-1/2 -translate-y-1/2 rounded-full bg-white shadow-[0_0_0_1px_rgb(27_27_31_/_0.5)]"
                                        />
                                    </button>
                                </div>
                            </div>

                            {/* Readout + Reset to center */}
                            <div className="flex h-[52px] items-center justify-between pl-5 pr-2 md:mt-3 md:h-8 md:px-0">
                                <output
                                    data-testid="focal-point-readout"
                                    className="font-mono text-[14px] font-medium tabular-nums text-ink"
                                >
                                    {formatFocalLabel(focal)}
                                </output>

                                {canEdit && (
                                    <Button
                                        type="button"
                                        variant="outline"
                                        size="sm"
                                        disabled={saving || isCentered}
                                        onClick={() => setFocal({ ...DEFAULT_FOCAL_POINT_PERCENT })}
                                        className="h-11 gap-1.5 border-transparent bg-transparent px-3 text-[14px] shadow-none hover:bg-subtle md:h-8 md:border-border md:bg-surface md:px-2.5 md:text-[13px] md:shadow-sm"
                                    >
                                        <RotateCcw className="h-4 w-4 md:h-3.5 md:w-3.5" strokeWidth={1.75} aria-hidden="true" />
                                        <span>Reset to center</span>
                                    </Button>
                                )}
                            </div>

                            {/* Keyboard hint (desktop only) */}
                            <div className="mt-2.5 hidden h-[22px] items-center gap-1 text-[12px] text-ink-secondary md:flex">
                                <Kbd className="min-w-5 justify-center">←</Kbd>
                                <Kbd className="min-w-5 justify-center">↑</Kbd>
                                <Kbd className="min-w-5 justify-center">↓</Kbd>
                                <Kbd className="min-w-5 justify-center">→</Kbd>
                                <span className="ml-1 mr-3.5">Move</span>
                                <Kbd>Shift</Kbd>
                                <span className="ml-1">Hold to move further</span>
                            </div>
                        </section>

                        {/* Right / Bottom Previews */}
                        <section
                            aria-label="Crop previews"
                            className="min-h-0 flex-1 overflow-y-auto overscroll-contain px-5 py-3.5 md:p-6"
                        >
                            <div
                                className={cn(
                                    'grid grid-cols-1 gap-6',
                                    sitePresets.length > 0 &&
                                        'lg:grid-cols-[minmax(0,535fr)_minmax(0,309fr)] lg:gap-8',
                                )}
                            >
                                {sitePresets.length > 0 && (
                                    <div data-testid="focal-site-presets">
                                        <h3 className="mb-2.5 text-[13px] font-semibold leading-5 text-ink">
                                            Sizes on this site
                                        </h3>
                                        <div className="space-y-3.5 md:space-y-4">
                                            {presetRows.map(([left, right]) => (
                                                <div
                                                    key={left.name}
                                                    className="flex items-start gap-3 md:gap-4"
                                                >
                                                    <figure
                                                        style={{
                                                            flex: `${clampPreviewFlex(left.aspect)} 1 0`,
                                                        }}
                                                        className="m-0 min-w-0"
                                                    >
                                                        {previewSrc && (
                                                            <FocalCropPreview
                                                                src={previewSrc}
                                                                srcWidth={orientedDims.width}
                                                                srcHeight={orientedDims.height}
                                                                targetAspect={left.aspect}
                                                                focal={focal}
                                                                aria-hidden
                                                                imgTestId={`focal-preview-preset-${left.name}`}
                                                            />
                                                        )}
                                                        <figcaption className="mt-1.5 flex items-baseline gap-2 whitespace-nowrap text-[13px] font-medium leading-5 text-ink">
                                                            <span className="truncate">{left.label}</span>
                                                            <span className="font-mono text-[11.5px] font-normal tabular-nums text-ink-muted">
                                                                {left.width} × {left.height}
                                                            </span>
                                                        </figcaption>
                                                    </figure>

                                                    {right && (
                                                        <figure
                                                            style={{
                                                                flex: `${clampPreviewFlex(right.aspect)} 1 0`,
                                                            }}
                                                            className="m-0 min-w-0"
                                                        >
                                                            {previewSrc && (
                                                                <FocalCropPreview
                                                                    src={previewSrc}
                                                                    srcWidth={orientedDims.width}
                                                                    srcHeight={orientedDims.height}
                                                                    targetAspect={right.aspect}
                                                                    focal={focal}
                                                                    aria-hidden
                                                                    imgTestId={`focal-preview-preset-${right.name}`}
                                                                />
                                                            )}
                                                            <figcaption className="mt-1.5 flex items-baseline gap-2 whitespace-nowrap text-[13px] font-medium leading-5 text-ink">
                                                                <span className="truncate">{right.label}</span>
                                                                <span className="font-mono text-[11.5px] font-normal tabular-nums text-ink-muted">
                                                                    {right.width} × {right.height}
                                                                </span>
                                                            </figcaption>
                                                        </figure>
                                                    )}
                                                </div>
                                            ))}
                                        </div>
                                    </div>
                                )}

                                {/* Common shapes */}
                                <div data-testid="focal-common-shapes">
                                    <h3 className="mb-2.5 text-[13px] font-semibold leading-5 text-ink">
                                        Common shapes
                                    </h3>
                                    <div className="space-y-3.5 md:space-y-4">
                                        <div className="flex items-start gap-3 md:gap-4">
                                            {COMMON_FOCAL_SHAPES.slice(0, 2).map((shape) => (
                                                <figure
                                                    key={shape.id}
                                                    style={{
                                                        flex: `${clampPreviewFlex(shape.aspect)} 1 0`,
                                                    }}
                                                    className="m-0 min-w-0"
                                                >
                                                    {previewSrc && (
                                                        <FocalCropPreview
                                                            src={previewSrc}
                                                            srcWidth={orientedDims.width}
                                                            srcHeight={orientedDims.height}
                                                            targetAspect={shape.aspect}
                                                            focal={focal}
                                                            aria-hidden
                                                            imgTestId={`focal-preview-shape-${shape.id}`}
                                                        />
                                                    )}
                                                    <figcaption className="mt-1.5 flex items-baseline gap-2 whitespace-nowrap text-[13px] font-medium leading-5 text-ink">
                                                        <span>{shape.label}</span>
                                                        <span className="font-mono text-[11.5px] font-normal text-ink-muted">
                                                            {shape.ratioLabel}
                                                        </span>
                                                    </figcaption>
                                                </figure>
                                            ))}
                                        </div>

                                        {COMMON_FOCAL_SHAPES.slice(2).map((shape) => (
                                            <div key={shape.id} className="flex items-start gap-3 md:gap-4">
                                                <figure
                                                    style={{
                                                        flex: `${clampPreviewFlex(shape.aspect)} 1 0`,
                                                    }}
                                                    className="m-0 min-w-0"
                                                >
                                                    {previewSrc && (
                                                        <FocalCropPreview
                                                            src={previewSrc}
                                                            srcWidth={orientedDims.width}
                                                            srcHeight={orientedDims.height}
                                                            targetAspect={shape.aspect}
                                                            focal={focal}
                                                            aria-hidden
                                                            imgTestId={`focal-preview-shape-${shape.id}`}
                                                        />
                                                    )}
                                                    <figcaption className="mt-1.5 flex items-baseline gap-2 whitespace-nowrap text-[13px] font-medium leading-5 text-ink">
                                                        <span>{shape.label}</span>
                                                        <span className="font-mono text-[11.5px] font-normal text-ink-muted">
                                                            {shape.ratioLabel}
                                                        </span>
                                                    </figcaption>
                                                </figure>
                                            </div>
                                        ))}
                                    </div>
                                </div>
                            </div>
                        </section>
                    </div>

                    {/* Footer */}
                    <footer className="flex shrink-0 flex-col gap-2.5 border-t border-border bg-canvas px-5 py-3 md:h-16 md:flex-row md:items-center md:gap-2 md:px-6 md:py-0">
                        <p className="text-[12px] leading-[18px] text-ink-secondary md:mr-auto md:text-[13px] md:leading-5">
                            Changes how this image is cropped everywhere it&apos;s used. The file
                            itself stays as it is.
                        </p>
                        <div className="flex items-center gap-2">
                            <Button
                                type="button"
                                variant="outline"
                                disabled={saving}
                                onClick={requestClose}
                                className="h-11 px-5 text-[15px] md:h-9 md:px-3.5 md:text-[14px]"
                            >
                                Cancel
                            </Button>
                            {canEdit && (
                                <Button
                                    type="button"
                                    disabled={saving}
                                    onClick={() => void submitSave()}
                                    className="h-11 flex-1 px-5 text-[15px] md:h-9 md:flex-none md:px-4 md:text-[14px]"
                                >
                                    {saving ? (
                                        <>
                                            <Loader2 className="h-4 w-4 animate-spin" aria-hidden="true" />
                                            <span>Saving…</span>
                                        </>
                                    ) : (
                                        <span>Save focal point</span>
                                    )}
                                </Button>
                            )}
                        </div>
                    </footer>
                </DialogContent>
            </Dialog>

            {/* Unsaved-Changes Confirmation Dialog (`z-[120]`, matching SlideoutStackContext) */}
            <AlertDialog open={confirmDiscardOpen} onOpenChange={setConfirmDiscardOpen}>
                <AlertDialogContent
                    onEscapeKeyDown={(event) => event.stopPropagation()}
                >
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
                                    You moved the focal point for{' '}
                                    <span className="font-medium text-ink">{asset.filename}</span>.
                                    Close anyway or save before closing?
                                </AlertDialogDescription>
                            </div>
                        </div>
                    </AlertDialogHeader>
                    <AlertDialogFooter className="sm:justify-between">
                        <button
                            type="button"
                            disabled={saving}
                            onClick={() => {
                                setConfirmDiscardOpen(false);
                                onOpenChange(false);
                            }}
                            className="inline-flex h-[var(--input-height)] items-center justify-center rounded-md px-3 text-sm font-medium text-danger transition-colors hover:bg-danger-soft cursor-pointer"
                        >
                            Discard Changes
                        </button>
                        <div className="flex flex-col-reverse gap-2 sm:flex-row">
                            <AlertDialogCancel disabled={saving}>Keep Editing</AlertDialogCancel>
                            {canEdit && (
                                <AlertDialogAction
                                    disabled={saving}
                                    onClick={(e) => {
                                        e.preventDefault();
                                        setConfirmDiscardOpen(false);
                                        void submitSave();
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
        </>
    );
}
