import * as React from 'react';
import { AlertTriangle, Loader2, RotateCcw, X } from 'lucide-react';
import { toast } from 'sonner';
import { CropCanvas } from '@/components/media/CropCanvas';
import { CropSizeSelector, type CropSizeSelection } from '@/components/media/CropSizeSelector';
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
import { cropAssetFile } from '@/lib/assetApi';
import { resolveCpPrefixFromDom } from '@/lib/csrf';
import {
    COMMON_CROP_SIZES,
    DEFAULT_FOCAL_POINT_PERCENT,
    buildDefaultCropStem,
    clampFocalPoint,
    computeEffectiveCropOutputSize,
    computeInitialCropRect,
    cropExtensionAndFormat,
    filterCoverPresets,
    moveCropRect,
    resizeCropRectByDelta,
    resizeCropRectFree,
    resizeCropRectLocked,
    resolveOrientedDimensions,
    type CropResizeHandle,
    type SiteCoverPreset,
} from '@/lib/focalPoint';
import { useOptionalPageProps } from '@/lib/optionalPage';
import { cn } from '@/lib/utils';
import type { SharedMediaPreset, SharedPageProps } from '@/types/inertia';
import type { AssetItemDto, CropRectFraction } from '@/types/media';

export interface CropImageDialogProps {
    open: boolean;
    onOpenChange: (open: boolean) => void;
    asset: AssetItemDto | null;
    /** Optional configured presets override (defaults to `page.props.mediaPresets`). */
    presets?: readonly SharedMediaPreset[];
    /** Optional server dimension limits override (defaults to `page.props.mediaLimits`). */
    maxWidth?: number;
    maxHeight?: number;
    /** Context-specific primary CTA (`Save as new image`, `Save and select`, `Save and use`). */
    saveLabel?: string;
    cropEndpoint?: string;
    /** Called after `POST /cp/assets/crop` succeeds with the newly created asset DTO. */
    onCropped?: (created: AssetItemDto) => void;
    /** Explicit opener control for reliable focus return on close. */
    openerElement?: HTMLElement | null;
    getReturnFocus?: () => HTMLElement | null | undefined;
}

interface DragSession {
    mode: 'move' | 'resize';
    handle?: CropResizeHandle;
    startPointerX: number;
    startPointerY: number;
    startRect: CropRectFraction;
}

function parsePositiveInt(raw: string): number | null {
    const trimmed = raw.trim();
    if (!/^\d+$/.test(trimmed)) return null;
    const value = Number.parseInt(trimmed, 10);
    return Number.isFinite(value) && value >= 1 ? value : null;
}

/**
 * Interactive Server-Side Crop Image Dialog (`V2.5`, Paraframe `frame:fc2xwsrfng`, `frame:pla8u0szce`,
 * and `frame:gdbwehzl12` mobile).
 *
 * - Never enlarges past the oriented source photo's pixels or configured `media.max_width`/`max_height`.
 * - Starts centered on the image's focal point and clamped to bounds; Reset returns to that state.
 * - Supports mouse, touch (44px touch targets), and keyboard (`←↑↓→` move, `+`/`-` resize).
 * - Selected size uses Coral state tokens; focus uses Ink/Bone; primary button uses Ink/Bone.
 * - Posts normalized `0..1` coordinates to `POST /cp/assets/crop` so cropping happens on the server
 *   from the original file.
 */
export function CropImageDialog({
    open,
    onOpenChange,
    asset,
    presets: presetsProp,
    maxWidth: maxWidthProp,
    maxHeight: maxHeightProp,
    saveLabel = 'Save as new image',
    cropEndpoint = `${resolveCpPrefixFromDom()}/assets/crop`,
    onCropped,
    openerElement,
    getReturnFocus,
}: CropImageDialogProps) {
    const pageProps = useOptionalPageProps<SharedPageProps>();
    const rawPresets = presetsProp ?? pageProps?.mediaPresets;
    const sitePresets = React.useMemo<SiteCoverPreset[]>(
        () => filterCoverPresets(rawPresets),
        [rawPresets],
    );
    const maxAllowedWidth = maxWidthProp ?? pageProps?.mediaLimits?.maxWidth ?? 4096;
    const maxAllowedHeight = maxHeightProp ?? pageProps?.mediaLimits?.maxHeight ?? 4096;

    const { setOpener, onCloseAutoFocus } = useReturnFocus(getReturnFocus);
    const imgRef = React.useRef<HTMLImageElement | null>(null);
    const cropBoxRef = React.useRef<HTMLDivElement | null>(null);
    const dragRef = React.useRef<DragSession | null>(null);

    const [naturalDims, setNaturalDims] = React.useState<{ width: number; height: number } | null>(
        null,
    );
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
    const ceilingDims = React.useMemo(
        () => ({
            width: Math.max(1, Math.min(orientedDims.width, maxAllowedWidth)),
            height: Math.max(1, Math.min(orientedDims.height, maxAllowedHeight)),
        }),
        [maxAllowedHeight, maxAllowedWidth, orientedDims.height, orientedDims.width],
    );

    const assetFocal = React.useMemo(
        () => clampFocalPoint(asset?.focalPoint ?? DEFAULT_FOCAL_POINT_PERCENT),
        [asset?.focalPoint],
    );

    const defaultSelection = React.useMemo<CropSizeSelection>(() => {
        const portrait = COMMON_CROP_SIZES.find((s) => s.id === 'common-portrait');
        if (portrait) {
            return {
                kind: 'common',
                id: portrait.id,
                label: portrait.label,
                width: portrait.width,
                height: portrait.height,
            };
        }
        if (sitePresets[0]) {
            return {
                kind: 'site',
                id: `site-${sitePresets[0].name}`,
                label: sitePresets[0].label,
                width: sitePresets[0].width,
                height: sitePresets[0].height,
            };
        }
        return { kind: 'custom' };
    }, [sitePresets]);

    const [selection, setSelection] = React.useState<CropSizeSelection>(defaultSelection);
    const [customWidthInput, setCustomWidthInput] = React.useState('1200');
    const [customHeightInput, setCustomHeightInput] = React.useState('800');
    const [aspectLocked, setAspectLocked] = React.useState(true);
    const [cropRect, setCropRect] = React.useState<CropRectFraction>({
        x: 0,
        y: 0,
        width: 1,
        height: 1,
    });
    const [filenameStem, setFilenameStem] = React.useState('');
    const [filenameTouched, setFilenameTouched] = React.useState(false);
    const [isDirty, setIsDirty] = React.useState(false);
    const [saving, setSaving] = React.useState(false);
    const [confirmDiscardOpen, setConfirmDiscardOpen] = React.useState(false);
    const [initializedForPath, setInitializedForPath] = React.useState<string | null>(null);

    React.useLayoutEffect(() => {
        if (!open) return;
        const active =
            openerElement ??
            (document.activeElement instanceof HTMLElement ? document.activeElement : null);
        setOpener(active);
    }, [open, openerElement, setOpener]);

    // Positive integers only; values larger than the photo or server cap are downscaled smoothly
    // rather than blocking Save.
    const parsedCustomW = parsePositiveInt(customWidthInput);
    const parsedCustomH = parsePositiveInt(customHeightInput);
    const customInvalid =
        selection.kind === 'custom' && (parsedCustomW === null || parsedCustomH === null);

    const effectiveOutput = React.useMemo(() => {
        if (selection.kind === 'custom') {
            if (!aspectLocked) {
                const w = Math.max(
                    1,
                    Math.min(
                        ceilingDims.width,
                        Math.round(cropRect.width * orientedDims.width),
                    ),
                );
                const h = Math.max(
                    1,
                    Math.min(
                        ceilingDims.height,
                        Math.round(cropRect.height * orientedDims.height),
                    ),
                );
                const overW = parsedCustomW !== null && parsedCustomW > ceilingDims.width;
                const overH = parsedCustomH !== null && parsedCustomH > ceilingDims.height;
                return {
                    width: w,
                    height: h,
                    capped: overW || overH,
                    constrainedBy:
                        overW && overH
                            ? ('both' as const)
                            : overW
                              ? ('width' as const)
                              : overH
                                ? ('height' as const)
                                : null,
                };
            }
            const reqW = parsedCustomW ?? ceilingDims.width;
            const reqH = parsedCustomH ?? ceilingDims.height;
            return computeEffectiveCropOutputSize(
                reqW,
                reqH,
                ceilingDims.width,
                ceilingDims.height,
            );
        }
        return computeEffectiveCropOutputSize(
            selection.width,
            selection.height,
            ceilingDims.width,
            ceilingDims.height,
        );
    }, [
        aspectLocked,
        ceilingDims.height,
        ceilingDims.width,
        cropRect.height,
        cropRect.width,
        orientedDims.height,
        orientedDims.width,
        parsedCustomH,
        parsedCustomW,
        selection,
    ]);

    const lockedAspect: number | null = React.useMemo(() => {
        if (selection.kind === 'custom') {
            if (!aspectLocked) return null;
            const reqW = parsedCustomW ?? effectiveOutput.width;
            const reqH = parsedCustomH ?? effectiveOutput.height;
            return reqW / Math.max(1, reqH);
        }
        return selection.width / Math.max(1, selection.height);
    }, [
        aspectLocked,
        effectiveOutput.height,
        effectiveOutput.width,
        parsedCustomH,
        parsedCustomW,
        selection,
    ]);

    const initCropForSelection = React.useCallback(
        (
            nextSel: CropSizeSelection,
            dims: { width: number; height: number },
            cap: { width: number; height: number },
            focal: { x: number; y: number },
            customW: number,
            customH: number,
        ) => {
            const reqW = nextSel.kind === 'custom' ? customW : nextSel.width;
            const reqH = nextSel.kind === 'custom' ? customH : nextSel.height;
            const aspect = Math.max(1, reqW) / Math.max(1, reqH);
            const eff = computeEffectiveCropOutputSize(reqW, reqH, cap.width, cap.height);
            const rect = computeInitialCropRect(dims.width, dims.height, aspect, focal);
            return { rect, eff };
        },
        [],
    );

    // Initialize state when dialog opens for an asset.
    React.useEffect(() => {
        if (!open || !asset) {
            setInitializedForPath(null);
            return;
        }
        if (initializedForPath === asset.path) return;

        const loadedImg = imgRef.current;
        const cachedNatural =
            loadedImg && loadedImg.complete && loadedImg.naturalWidth > 0 && loadedImg.naturalHeight > 0
                ? { width: loadedImg.naturalWidth, height: loadedImg.naturalHeight }
                : null;
        const dims = resolveOrientedDimensions(
            asset.width,
            asset.height,
            cachedNatural?.width,
            cachedNatural?.height,
        );
        const cap = {
            width: Math.max(1, Math.min(dims.width, maxAllowedWidth)),
            height: Math.max(1, Math.min(dims.height, maxAllowedHeight)),
        };
        const focal = clampFocalPoint(asset.focalPoint ?? DEFAULT_FOCAL_POINT_PERCENT);
        const initialSel = defaultSelection;
        const initCustomW = Math.min(cap.width, 1200);
        const initCustomH = Math.min(cap.height, 800);
        const { rect, eff } = initCropForSelection(
            initialSel,
            dims,
            cap,
            focal,
            initCustomW,
            initCustomH,
        );

        setNaturalDims(cachedNatural);
        setSelection(initialSel);
        setCustomWidthInput(String(initCustomW));
        setCustomHeightInput(String(initCustomH));
        setAspectLocked(true);
        setCropRect(rect);
        setFilenameStem(buildDefaultCropStem(asset.filename, eff.width, eff.height));
        setFilenameTouched(false);
        setIsDirty(false);
        setConfirmDiscardOpen(false);
        setInitializedForPath(asset.path);
    }, [
        open,
        asset,
        defaultSelection,
        initCropForSelection,
        initializedForPath,
        maxAllowedHeight,
        maxAllowedWidth,
    ]);

    // When the image loads and reveals rotated EXIF dimensions differing from stale sidecar dims,
    // always recompute the crop rect for the active selection so client and server numbers agree
    // even if the user switched presets before the preview finished loading.
    const prevDimsRef = React.useRef<{ width: number; height: number } | null>(null);
    React.useEffect(() => {
        if (!open || !asset) {
            prevDimsRef.current = null;
            return;
        }
        const prev = prevDimsRef.current;
        prevDimsRef.current = orientedDims;
        if (!prev || (prev.width === orientedDims.width && prev.height === orientedDims.height)) {
            return;
        }
        const cw = parsedCustomW ?? Math.min(ceilingDims.width, 1200);
        const ch = parsedCustomH ?? Math.min(ceilingDims.height, 800);
        const { rect, eff } = initCropForSelection(
            selection,
            orientedDims,
            ceilingDims,
            assetFocal,
            cw,
            ch,
        );
        setCropRect(rect);
        if (!filenameTouched) {
            setFilenameStem(buildDefaultCropStem(asset.filename, eff.width, eff.height));
        }
    }, [
        asset,
        assetFocal,
        ceilingDims,
        filenameTouched,
        initCropForSelection,
        open,
        orientedDims,
        parsedCustomH,
        parsedCustomW,
        selection,
    ]);

    // Keep default filename synced when user hasn't manually edited it.
    React.useEffect(() => {
        if (!open || !asset || filenameTouched) return;
        setFilenameStem(
            buildDefaultCropStem(asset.filename, effectiveOutput.width, effectiveOutput.height),
        );
    }, [asset, effectiveOutput.height, effectiveOutput.width, filenameTouched, open]);

    const handleSelectSize = (nextSel: CropSizeSelection) => {
        setSelection(nextSel);
        setIsDirty(true);
        const cw = parsedCustomW ?? effectiveOutput.width;
        const ch = parsedCustomH ?? effectiveOutput.height;
        const { rect } = initCropForSelection(
            nextSel,
            orientedDims,
            ceilingDims,
            assetFocal,
            cw,
            ch,
        );
        setCropRect(rect);
    };

    const handleCustomDimensionChange = (axis: 'width' | 'height', raw: string) => {
        if (axis === 'width') {
            setCustomWidthInput(raw);
        } else {
            setCustomHeightInput(raw);
        }
        setIsDirty(true);

        const nextW = axis === 'width' ? parsePositiveInt(raw) : parsedCustomW;
        const nextH = axis === 'height' ? parsePositiveInt(raw) : parsedCustomH;
        if (!nextW || !nextH) return;

        if (aspectLocked) {
            const aspect = nextW / nextH;
            setCropRect(
                computeInitialCropRect(orientedDims.width, orientedDims.height, aspect, assetFocal),
            );
        } else {
            const clampedW = Math.min(nextW, ceilingDims.width);
            const clampedH = Math.min(nextH, ceilingDims.height);
            const normW = Math.min(1, clampedW / orientedDims.width);
            const normH = Math.min(1, clampedH / orientedDims.height);
            const cx = cropRect.x + cropRect.width / 2;
            const cy = cropRect.y + cropRect.height / 2;
            setCropRect({
                x: Math.max(0, Math.min(1 - normW, cx - normW / 2)),
                y: Math.max(0, Math.min(1 - normH, cy - normH / 2)),
                width: normW,
                height: normH,
            });
        }
    };

    const handleToggleLock = () => {
        const nextLocked = !aspectLocked;
        setAspectLocked(nextLocked);
        setIsDirty(true);
        if (!nextLocked) {
            // Sync inputs to current crop pixel box when unlocking so dragging feels continuous.
            const pxW = Math.max(1, Math.round(cropRect.width * orientedDims.width));
            const pxH = Math.max(1, Math.round(cropRect.height * orientedDims.height));
            setCustomWidthInput(String(pxW));
            setCustomHeightInput(String(pxH));
            return;
        }
        // When re-locking, reshape `cropRect` to match the typed Width/Height aspect ratio
        // centered around the current crop center so saving never distorts proportions.
        if (parsedCustomW && parsedCustomH) {
            const aspect = parsedCustomW / parsedCustomH;
            const centerFocal = {
                x: (cropRect.x + cropRect.width / 2) * 100,
                y: (cropRect.y + cropRect.height / 2) * 100,
            };
            setCropRect(
                computeInitialCropRect(orientedDims.width, orientedDims.height, aspect, centerFocal),
            );
        }
    };

    const handleResetCrop = () => {
        const cw = parsedCustomW ?? Math.min(ceilingDims.width, 1200);
        const ch = parsedCustomH ?? Math.min(ceilingDims.height, 800);
        const { rect } = initCropForSelection(
            selection,
            orientedDims,
            ceilingDims,
            assetFocal,
            cw,
            ch,
        );
        setCropRect(rect);
        if (selection.kind === 'custom' && !aspectLocked) {
            const pxW = Math.max(1, Math.round(rect.width * orientedDims.width));
            const pxH = Math.max(1, Math.round(rect.height * orientedDims.height));
            setCustomWidthInput(String(pxW));
            setCustomHeightInput(String(pxH));
        }
    };

    const pointerToNorm = React.useCallback((clientX: number, clientY: number) => {
        const imgEl = imgRef.current;
        if (!imgEl) return null;
        const rect = imgEl.getBoundingClientRect();
        if (rect.width <= 0 || rect.height <= 0) return null;
        return {
            x: (clientX - rect.left) / rect.width,
            y: (clientY - rect.top) / rect.height,
        };
    }, []);

    const startDrag = (
        event: React.PointerEvent<HTMLElement>,
        mode: 'move' | 'resize',
        handle?: CropResizeHandle,
    ) => {
        if (saving) return;
        event.preventDefault();
        event.stopPropagation();
        const pt = pointerToNorm(event.clientX, event.clientY);
        if (!pt) return;
        cropBoxRef.current?.focus();
        if (typeof event.currentTarget.setPointerCapture === 'function') {
            try {
                event.currentTarget.setPointerCapture(event.pointerId);
            } catch {
                // Synthetic pointer events in JSDOM.
            }
        }
        dragRef.current = {
            mode,
            handle,
            startPointerX: pt.x,
            startPointerY: pt.y,
            startRect: cropRect,
        };
    };

    const handlePointerMove = (event: React.PointerEvent<HTMLElement>) => {
        const drag = dragRef.current;
        if (!drag || saving) return;
        const pt = pointerToNorm(event.clientX, event.clientY);
        if (!pt) return;

        if (drag.mode === 'move') {
            const dx = pt.x - drag.startPointerX;
            const dy = pt.y - drag.startPointerY;
            setCropRect(moveCropRect(drag.startRect, dx, dy));
            setIsDirty(true);
            return;
        }

        if (drag.mode === 'resize' && drag.handle) {
            if (lockedAspect !== null) {
                if (
                    drag.handle === 'nw' ||
                    drag.handle === 'ne' ||
                    drag.handle === 'sw' ||
                    drag.handle === 'se'
                ) {
                    const nextRect = resizeCropRectLocked(
                        drag.startRect,
                        drag.handle,
                        pt.x,
                        pt.y,
                        orientedDims.width,
                        orientedDims.height,
                        lockedAspect,
                        effectiveOutput.width,
                        effectiveOutput.height,
                    );
                    setCropRect(nextRect);
                    setIsDirty(true);
                }
            } else {
                const nextRect = resizeCropRectFree(
                    drag.startRect,
                    drag.handle,
                    pt.x,
                    pt.y,
                    orientedDims.width,
                    orientedDims.height,
                );
                setCropRect(nextRect);
                const nextW = Math.max(
                    1,
                    Math.min(ceilingDims.width, Math.round(nextRect.width * orientedDims.width)),
                );
                const nextH = Math.max(
                    1,
                    Math.min(ceilingDims.height, Math.round(nextRect.height * orientedDims.height)),
                );
                setCustomWidthInput(String(nextW));
                setCustomHeightInput(String(nextH));
                setIsDirty(true);
            }
        }
    };

    const endDrag = (event: React.PointerEvent<HTMLElement>) => {
        if (!dragRef.current) return;
        dragRef.current = null;
        if (typeof event.currentTarget.releasePointerCapture === 'function') {
            try {
                event.currentTarget.releasePointerCapture(event.pointerId);
            } catch {
                // Synthetic pointer events in JSDOM.
            }
        }
    };

    const handleCropKeyDown = (event: React.KeyboardEvent<HTMLDivElement>) => {
        if (saving) return;
        const moveStep = event.shiftKey ? 0.1 : 0.02;
        const resizeStep = event.shiftKey ? 0.15 : 0.05;

        if (event.key === 'ArrowLeft') {
            event.preventDefault();
            setCropRect((prev) => moveCropRect(prev, -moveStep, 0));
            setIsDirty(true);
        } else if (event.key === 'ArrowRight') {
            event.preventDefault();
            setCropRect((prev) => moveCropRect(prev, moveStep, 0));
            setIsDirty(true);
        } else if (event.key === 'ArrowUp') {
            event.preventDefault();
            setCropRect((prev) => moveCropRect(prev, 0, -moveStep));
            setIsDirty(true);
        } else if (event.key === 'ArrowDown') {
            event.preventDefault();
            setCropRect((prev) => moveCropRect(prev, 0, moveStep));
            setIsDirty(true);
        } else if (event.key === '+' || event.key === '=') {
            event.preventDefault();
            const nextRect = resizeCropRectByDelta(
                cropRect,
                resizeStep,
                orientedDims.width,
                orientedDims.height,
                lockedAspect,
                lockedAspect !== null ? effectiveOutput.width : 1,
                lockedAspect !== null ? effectiveOutput.height : 1,
            );
            setCropRect(nextRect);
            if (selection.kind === 'custom' && !aspectLocked) {
                setCustomWidthInput(
                    String(
                        Math.max(
                            1,
                            Math.min(ceilingDims.width, Math.round(nextRect.width * orientedDims.width)),
                        ),
                    ),
                );
                setCustomHeightInput(
                    String(
                        Math.max(
                            1,
                            Math.min(ceilingDims.height, Math.round(nextRect.height * orientedDims.height)),
                        ),
                    ),
                );
            }
            setIsDirty(true);
        } else if (event.key === '-' || event.key === '_') {
            event.preventDefault();
            const nextRect = resizeCropRectByDelta(
                cropRect,
                -resizeStep,
                orientedDims.width,
                orientedDims.height,
                lockedAspect,
                lockedAspect !== null ? effectiveOutput.width : 1,
                lockedAspect !== null ? effectiveOutput.height : 1,
            );
            setCropRect(nextRect);
            if (selection.kind === 'custom' && !aspectLocked) {
                setCustomWidthInput(
                    String(
                        Math.max(
                            1,
                            Math.min(ceilingDims.width, Math.round(nextRect.width * orientedDims.width)),
                        ),
                    ),
                );
                setCustomHeightInput(
                    String(
                        Math.max(
                            1,
                            Math.min(ceilingDims.height, Math.round(nextRect.height * orientedDims.height)),
                        ),
                    ),
                );
            }
            setIsDirty(true);
        } else if (event.key === 'Home' || event.key === '0') {
            event.preventDefault();
            handleResetCrop();
        }
    };

    const trimmedFilename = filenameStem.trim();
    const canSubmit = !saving && !customInvalid && trimmedFilename.length > 0;

    const submitCrop = React.useCallback(async (): Promise<boolean> => {
        if (!asset || !canSubmit) return false;
        setSaving(true);
        try {
            const res = await cropAssetFile({
                path: asset.path,
                crop: cropRect,
                outputWidth: effectiveOutput.width,
                outputHeight: effectiveOutput.height,
                filename: trimmedFilename,
                cropUrl: cropEndpoint,
            });
            if (res.renamed) {
                toast.success(`Saved as "${res.asset.filename}" (name was already taken).`);
            } else {
                toast.success(`Saved "${res.asset.filename}".`);
            }
            setIsDirty(false);
            onCropped?.(res.asset);
            onOpenChange(false);
            return true;
        } catch (err) {
            toast.error(err instanceof Error ? err.message : 'Failed to crop image.');
            return false;
        } finally {
            setSaving(false);
        }
    }, [
        asset,
        canSubmit,
        cropEndpoint,
        cropRect,
        effectiveOutput.height,
        effectiveOutput.width,
        onCropped,
        onOpenChange,
        trimmedFilename,
    ]);

    useSaveScope({
        scopeId: `crop-dialog-${asset?.path ?? 'none'}`,
        priority: 30,
        isDirty: canSubmit,
        isSaving: saving,
        enabled: open && Boolean(asset) && !confirmDiscardOpen,
        onSave: async () => {
            await submitCrop();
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
    const { ext, formatLabel } = cropExtensionAndFormat(asset);
    const cappedByLimit =
        ceilingDims.width < orientedDims.width || ceilingDims.height < orientedDims.height;
    const customWarningText =
        selection.kind === 'custom' && !customInvalid && effectiveOutput.capped
            ? cappedByLimit
                ? `Maximum output size on this site is ${ceilingDims.width} × ${ceilingDims.height}, so the crop saves at ${effectiveOutput.width} × ${effectiveOutput.height}.`
                : effectiveOutput.constrainedBy === 'width'
                  ? `This photo is ${orientedDims.width} px wide, so the crop saves at ${effectiveOutput.width} × ${effectiveOutput.height}.`
                  : effectiveOutput.constrainedBy === 'height'
                    ? `This photo is ${orientedDims.height} px tall, so the crop saves at ${effectiveOutput.width} × ${effectiveOutput.height}.`
                    : `This photo is ${orientedDims.width} × ${orientedDims.height}, so the crop saves at ${effectiveOutput.width} × ${effectiveOutput.height}.`
            : null;
    const customShapeAspect =
        (parsedCustomW ?? effectiveOutput.width) / Math.max(1, parsedCustomH ?? effectiveOutput.height);

    return (
        <>
            <Dialog
                open={open}
                onOpenChange={(nextOpen) => {
                    if (!nextOpen) requestClose();
                }}
            >
                <DialogContent
                    data-testid="crop-image-dialog"
                    hideCloseButton
                    overlayClassName="z-[115] bg-scrim-light"
                    floatingZIndex={125}
                    onOpenAutoFocus={(event) => {
                        event.preventDefault();
                        cropBoxRef.current?.focus();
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
                        'inset-0 left-0 top-0 h-[100dvh] w-screen max-w-none translate-x-0 translate-y-0 rounded-none border-0',
                        'md:inset-auto md:left-1/2 md:top-1/2 md:h-auto md:max-h-[calc(100vh-48px)] md:w-[min(1344px,calc(100vw-48px))] md:-translate-x-1/2 md:-translate-y-1/2 md:rounded-xl md:border md:border-border-strong',
                    )}
                >
                    {/* Header */}
                    <header className="flex h-14 shrink-0 items-center gap-2.5 border-b border-border pl-4 pr-1.5 md:pl-6 md:pr-3.5">
                        <div className="flex min-w-0 flex-1 flex-col md:flex-row md:items-baseline md:gap-2.5">
                            <DialogTitle className="text-[16px] font-semibold leading-snug text-ink">
                                Crop image
                            </DialogTitle>
                            <DialogDescription className="truncate text-[12px] text-ink-muted md:text-[13px]">
                                {asset.filename}
                            </DialogDescription>
                        </div>

                        {/* Mobile Reset in header (`frame:gdbwehzl12`) */}
                        <Button
                            type="button"
                            variant="ghost"
                            size="sm"
                            disabled={saving}
                            onClick={handleResetCrop}
                            className="h-11 gap-1.5 px-2.5 text-[14px] text-ink md:hidden"
                        >
                            <RotateCcw className="h-4 w-4" strokeWidth={1.75} aria-hidden="true" />
                            <span>Reset</span>
                        </Button>

                        {/* Desktop Esc + Close */}
                        <div className="hidden shrink-0 items-center gap-1.5 md:flex">
                            <Kbd>Esc</Kbd>
                            <button
                                type="button"
                                onClick={requestClose}
                                aria-label="Close crop dialog"
                                className="inline-flex h-7 w-7 items-center justify-center rounded-md text-ink-muted transition-colors hover:bg-subtle hover:text-ink cursor-pointer"
                            >
                                <X className="h-4 w-4" strokeWidth={1.5} aria-hidden="true" />
                            </button>
                        </div>
                    </header>

                    {/* Body */}
                    <div className="flex min-h-0 flex-1 flex-col overflow-y-auto md:h-[496px] md:flex-row md:overflow-hidden">
                        <CropCanvas
                            previewSrc={previewSrc}
                            altText={asset.alt || asset.filename}
                            orientedDims={orientedDims}
                            cropRect={cropRect}
                            showEdgeHandles={selection.kind === 'custom' && !aspectLocked}
                            saving={saving}
                            imgRef={imgRef}
                            cropBoxRef={cropBoxRef}
                            onImageNaturalLoad={(width, height) =>
                                setNaturalDims({ width, height })
                            }
                            onStartDrag={startDrag}
                            onPointerMove={handlePointerMove}
                            onEndDrag={endDrag}
                            onKeyDown={handleCropKeyDown}
                            onReset={handleResetCrop}
                        />

                        {/* Right / Bottom Size Selector & File Name */}
                        <section
                            aria-label="Size and file"
                            className="flex shrink-0 flex-col px-4 pb-5 pt-3 md:w-[580px] md:overflow-y-auto md:px-6 md:pb-6 md:pt-5"
                        >
                            <CropSizeSelector
                                sitePresets={sitePresets}
                                selection={selection}
                                orientedDims={orientedDims}
                                ceilingDims={ceilingDims}
                                customWidthInput={customWidthInput}
                                customHeightInput={customHeightInput}
                                aspectLocked={aspectLocked}
                                customInvalid={customInvalid}
                                customWarningText={customWarningText}
                                customShapeAspect={customShapeAspect}
                                onSelectSize={handleSelectSize}
                                onCustomDimensionChange={handleCustomDimensionChange}
                                onToggleLock={handleToggleLock}
                            />

                            {/* File name & output summary */}
                            <div className="mt-3 border-t border-border pt-3 md:mt-auto md:pt-4">
                                <div className="grid grid-cols-1 gap-2 md:grid-cols-[minmax(0,1fr)_auto] md:items-center md:gap-x-6 md:gap-y-1.5">
                                    <label
                                        htmlFor="crop-filename-input"
                                        className="text-[13px] font-medium leading-5 text-ink"
                                    >
                                        File name
                                    </label>
                                    <span className="hidden text-[13px] font-medium leading-5 text-ink md:block">
                                        Saves as
                                    </span>

                                    <div className="flex h-12 overflow-hidden rounded-sm border border-border-strong bg-surface focus-within:outline-2 focus-within:outline-offset-2 focus-within:outline-border-focus md:h-9">
                                        <input
                                            id="crop-filename-input"
                                            type="text"
                                            value={filenameStem}
                                            spellCheck={false}
                                            disabled={saving}
                                            onChange={(e) => {
                                                setFilenameStem(e.target.value);
                                                setFilenameTouched(true);
                                                setIsDirty(true);
                                            }}
                                            className="min-w-0 flex-1 bg-transparent px-3 font-mono text-[15px] text-ink outline-none md:text-[13px]"
                                        />
                                        <span className="grid place-items-center border-l border-border bg-subtle px-3 font-mono text-[13px] text-ink-secondary">
                                            {ext}
                                        </span>
                                    </div>

                                    <output
                                        data-testid="crop-saves-as"
                                        className="hidden whitespace-nowrap font-mono text-[13px] font-medium tabular-nums text-ink md:block"
                                    >
                                        {effectiveOutput.width} × {effectiveOutput.height},{' '}
                                        {formatLabel}
                                    </output>

                                    {/* Desktop folder note */}
                                    <p className="hidden text-[12px] leading-[18px] text-ink-secondary md:col-span-2 md:block">
                                        Saved in{' '}
                                        <span className="font-mono text-ink">
                                            {asset.folder || 'asset root'}
                                        </span>
                                    </p>

                                    {/* Mobile dl summary (`frame:gdbwehzl12`) */}
                                    <dl className="mt-2 grid grid-cols-[80px_1fr] gap-y-1.5 text-[13px] md:hidden">
                                        <dt className="text-ink-secondary">Saved in</dt>
                                        <dd className="font-mono text-ink">
                                            {asset.folder || 'asset root'}
                                        </dd>
                                        <dt className="text-ink-secondary">Saves as</dt>
                                        <dd className="font-mono tabular-nums text-ink">
                                            {effectiveOutput.width} × {effectiveOutput.height},{' '}
                                            {formatLabel}
                                        </dd>
                                    </dl>
                                    <p className="mt-2 text-[12px] leading-[18px] text-ink-secondary md:hidden">
                                        The original stays as it is. Its alt text, caption, and
                                        credit are copied to the new image.
                                    </p>
                                </div>
                            </div>
                        </section>
                    </div>

                    {/* Footer */}
                    <footer className="flex shrink-0 items-center gap-2 border-t border-border bg-canvas px-4 py-2.5 md:h-16 md:px-6 md:py-0">
                        <p className="hidden text-[13px] leading-5 text-ink-secondary md:mr-auto md:block">
                            The original stays as it is. Its alt text, caption, and credit are
                            copied to the new image.
                        </p>
                        <Button
                            type="button"
                            variant="outline"
                            disabled={saving}
                            onClick={requestClose}
                            className="h-12 px-5 text-[15px] md:h-9 md:px-3.5 md:text-[14px]"
                        >
                            Cancel
                        </Button>
                        <Button
                            type="button"
                            disabled={!canSubmit}
                            onClick={() => void submitCrop()}
                            className="h-12 flex-1 px-5 text-[15px] md:h-9 md:flex-none md:px-4 md:text-[14px]"
                        >
                            {saving ? (
                                <>
                                    <Loader2 className="h-4 w-4 animate-spin" aria-hidden="true" />
                                    <span>Saving…</span>
                                </>
                            ) : (
                                <span>{saveLabel}</span>
                            )}
                        </Button>
                    </footer>
                </DialogContent>
            </Dialog>

            {/* Unsaved-Changes Confirmation Dialog (`z-[120]`) */}
            <AlertDialog open={confirmDiscardOpen} onOpenChange={setConfirmDiscardOpen}>
                <AlertDialogContent onEscapeKeyDown={(event) => event.stopPropagation()}>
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
                                    You adjusted the crop settings for{' '}
                                    <span className="font-medium text-ink">{asset.filename}</span>.
                                    Close anyway or save the new cropped image first?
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
                            {canSubmit && (
                                <AlertDialogAction
                                    disabled={saving}
                                    onClick={(e) => {
                                        e.preventDefault();
                                        setConfirmDiscardOpen(false);
                                        void submitCrop();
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
