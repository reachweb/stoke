import * as React from 'react';
import { useOptionalPageProps } from '@/lib/optionalPage';
import { AlertTriangle, Image as ImageIcon, Loader2, Lock, RotateCcw, Unlock, X } from 'lucide-react';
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
    shapeIconDimensions,
    type CropResizeHandle,
    type SiteCoverPreset,
} from '@/lib/focalPoint';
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

type SizeSelection =
    | { kind: 'site'; id: string; label: string; width: number; height: number }
    | { kind: 'common'; id: string; label: string; width: number; height: number }
    | { kind: 'custom' };

interface DragSession {
    mode: 'move' | 'resize';
    handle?: CropResizeHandle;
    startPointerX: number;
    startPointerY: number;
    startRect: CropRectFraction;
}

function formatNameList(names: string[]): string {
    if (names.length === 0) return '';
    if (names.length === 1) return names[0];
    if (names.length === 2) return `${names[0]} and ${names[1]}`;
    return `${names.slice(0, -1).join(', ')}, and ${names[names.length - 1]}`;
}

function parsePositiveInt(raw: string): number | null {
    const trimmed = raw.trim();
    if (!/^\d+$/.test(trimmed)) return null;
    const value = Number.parseInt(trimmed, 10);
    return Number.isFinite(value) && value >= 1 ? value : null;
}

const CORNER_HANDLES: ReadonlyArray<{
    id: 'nw' | 'ne' | 'sw' | 'se';
    label: string;
    posClass: string;
    cursorClass: string;
}> = [
    { id: 'nw', label: 'Resize top-left corner', posClass: 'left-0 top-0', cursorClass: 'cursor-nwse-resize' },
    { id: 'ne', label: 'Resize top-right corner', posClass: 'left-full top-0', cursorClass: 'cursor-nesw-resize' },
    { id: 'sw', label: 'Resize bottom-left corner', posClass: 'left-0 top-full', cursorClass: 'cursor-nesw-resize' },
    { id: 'se', label: 'Resize bottom-right corner', posClass: 'left-full top-full', cursorClass: 'cursor-nwse-resize' },
];

const EDGE_HANDLES: ReadonlyArray<{
    id: 'n' | 's' | 'e' | 'w';
    label: string;
    posClass: string;
    cursorClass: string;
    barClass: string;
}> = [
    { id: 'n', label: 'Resize top edge', posClass: 'left-1/2 top-0', cursorClass: 'cursor-ns-resize', barClass: 'h-1.5 w-6' },
    { id: 's', label: 'Resize bottom edge', posClass: 'left-1/2 top-full', cursorClass: 'cursor-ns-resize', barClass: 'h-1.5 w-6' },
    { id: 'w', label: 'Resize left edge', posClass: 'left-0 top-1/2', cursorClass: 'cursor-ew-resize', barClass: 'h-6 w-1.5' },
    { id: 'e', label: 'Resize right edge', posClass: 'left-full top-1/2', cursorClass: 'cursor-ew-resize', barClass: 'h-6 w-1.5' },
];

/**
 * Interactive Server-Side Crop Image Dialog (`V2.5`, Paraframe `frame:fc2xwsrfng`, `frame:pla8u0szce`,
 * and `frame:gdbwehzl12` mobile).
 *
 * - Never enlarges past the oriented source photo's real pixels.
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
    const imageAspect = orientedDims.width / Math.max(1, orientedDims.height);
    const assetFocal = React.useMemo(
        () => clampFocalPoint(asset?.focalPoint ?? DEFAULT_FOCAL_POINT_PERCENT),
        [asset?.focalPoint],
    );

    const defaultSelection = React.useMemo<SizeSelection>(() => {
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

    const [selection, setSelection] = React.useState<SizeSelection>(defaultSelection);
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

    // Compute active requested dimensions and effective (never-enlarged) output dimensions.
    const parsedCustomW = parsePositiveInt(customWidthInput);
    const parsedCustomH = parsePositiveInt(customHeightInput);
    const customInvalid =
        selection.kind === 'custom' &&
        (parsedCustomW === null ||
            parsedCustomH === null ||
            parsedCustomW > maxAllowedWidth ||
            parsedCustomH > maxAllowedHeight);

    const effectiveOutput = React.useMemo(() => {
        if (selection.kind === 'custom') {
            if (!aspectLocked) {
                const w = Math.max(
                    1,
                    Math.min(
                        orientedDims.width,
                        maxAllowedWidth,
                        Math.round(cropRect.width * orientedDims.width),
                    ),
                );
                const h = Math.max(
                    1,
                    Math.min(
                        orientedDims.height,
                        maxAllowedHeight,
                        Math.round(cropRect.height * orientedDims.height),
                    ),
                );
                const overW = parsedCustomW !== null && parsedCustomW > orientedDims.width;
                const overH = parsedCustomH !== null && parsedCustomH > orientedDims.height;
                return {
                    width: w,
                    height: h,
                    capped: overW || overH,
                    constrainedBy:
                        overW && overH ? ('both' as const) : overW ? ('width' as const) : overH ? ('height' as const) : null,
                };
            }
            const reqW = parsedCustomW ?? orientedDims.width;
            const reqH = parsedCustomH ?? orientedDims.height;
            return computeEffectiveCropOutputSize(
                reqW,
                reqH,
                orientedDims.width,
                orientedDims.height,
            );
        }
        return computeEffectiveCropOutputSize(
            selection.width,
            selection.height,
            orientedDims.width,
            orientedDims.height,
        );
    }, [
        aspectLocked,
        cropRect.height,
        cropRect.width,
        maxAllowedHeight,
        maxAllowedWidth,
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
    }, [aspectLocked, effectiveOutput.height, effectiveOutput.width, parsedCustomH, parsedCustomW, selection]);

    const initCropForSelection = React.useCallback(
        (
            nextSel: SizeSelection,
            dims: { width: number; height: number },
            focal: { x: number; y: number },
            customW: number,
            customH: number,
        ) => {
            const reqW = nextSel.kind === 'custom' ? customW : nextSel.width;
            const reqH = nextSel.kind === 'custom' ? customH : nextSel.height;
            const aspect = Math.max(1, reqW) / Math.max(1, reqH);
            const eff = computeEffectiveCropOutputSize(reqW, reqH, dims.width, dims.height);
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

        const dims = resolveOrientedDimensions(asset.width, asset.height, null, null);
        const focal = clampFocalPoint(asset.focalPoint ?? DEFAULT_FOCAL_POINT_PERCENT);
        const initialSel = defaultSelection;
        const initCustomW = Math.min(dims.width, 1200);
        const initCustomH = Math.min(dims.height, 800);
        const { rect, eff } = initCropForSelection(initialSel, dims, focal, initCustomW, initCustomH);

        setNaturalDims(null);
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
    }, [open, asset, defaultSelection, initCropForSelection, initializedForPath]);

    // When the image loads and reveals rotated EXIF dimensions differing from stale sidecar dims,
    // recompute the initial crop rect and untouched filename so client numbers agree with server.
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
        if (!isDirty) {
            const cw = parsedCustomW ?? Math.min(orientedDims.width, 1200);
            const ch = parsedCustomH ?? Math.min(orientedDims.height, 800);
            const { rect, eff } = initCropForSelection(selection, orientedDims, assetFocal, cw, ch);
            setCropRect(rect);
            if (!filenameTouched) {
                setFilenameStem(buildDefaultCropStem(asset.filename, eff.width, eff.height));
            }
        }
    }, [
        asset,
        assetFocal,
        filenameTouched,
        initCropForSelection,
        isDirty,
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

    const handleSelectSize = (nextSel: SizeSelection) => {
        setSelection(nextSel);
        setIsDirty(true);
        if (nextSel.kind === 'custom') {
            const cw = parsedCustomW ?? effectiveOutput.width;
            const ch = parsedCustomH ?? effectiveOutput.height;
            const { rect } = initCropForSelection(nextSel, orientedDims, assetFocal, cw, ch);
            setCropRect(rect);
            return;
        }
        const { rect } = initCropForSelection(
            nextSel,
            orientedDims,
            assetFocal,
            parsedCustomW ?? orientedDims.width,
            parsedCustomH ?? orientedDims.height,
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
            setCropRect(computeInitialCropRect(orientedDims.width, orientedDims.height, aspect, assetFocal));
        } else {
            const clampedW = Math.min(nextW, orientedDims.width);
            const clampedH = Math.min(nextH, orientedDims.height);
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
        }
    };

    const handleResetCrop = () => {
        const cw = parsedCustomW ?? Math.min(orientedDims.width, 1200);
        const ch = parsedCustomH ?? Math.min(orientedDims.height, 800);
        const { rect } = initCropForSelection(selection, orientedDims, assetFocal, cw, ch);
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
                const nextW = Math.max(1, Math.round(nextRect.width * orientedDims.width));
                const nextH = Math.max(1, Math.round(nextRect.height * orientedDims.height));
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
                setCustomWidthInput(String(Math.max(1, Math.round(nextRect.width * orientedDims.width))));
                setCustomHeightInput(String(Math.max(1, Math.round(nextRect.height * orientedDims.height))));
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
                setCustomWidthInput(String(Math.max(1, Math.round(nextRect.width * orientedDims.width))));
                setCustomHeightInput(String(Math.max(1, Math.round(nextRect.height * orientedDims.height))));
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

    // Compute which preset/common sizes get downscaled so the note mirrors the frames cleanly.
    const cappedSizeNames = React.useMemo(() => {
        const names: string[] = [];
        for (const preset of sitePresets) {
            const eff = computeEffectiveCropOutputSize(
                preset.width,
                preset.height,
                orientedDims.width,
                orientedDims.height,
            );
            if (eff.capped) names.push(preset.label);
        }
        for (const common of COMMON_CROP_SIZES) {
            const eff = computeEffectiveCropOutputSize(
                common.width,
                common.height,
                orientedDims.width,
                orientedDims.height,
            );
            if (eff.capped) names.push(common.label);
        }
        return names;
    }, [orientedDims.height, orientedDims.width, sitePresets]);

    if (!open || !asset) {
        return null;
    }

    const previewSrc = asset.previewUrl ?? asset.thumbUrl ?? asset.url;
    const { ext, formatLabel } = cropExtensionAndFormat(asset);
    const cropPxW = Math.max(1, Math.round(cropRect.width * orientedDims.width));
    const cropPxH = Math.max(1, Math.round(cropRect.height * orientedDims.height));
    const customWarningText =
        selection.kind === 'custom' && !customInvalid && effectiveOutput.capped
            ? effectiveOutput.constrainedBy === 'width'
                ? `This photo is ${orientedDims.width} px wide, so the crop saves at ${effectiveOutput.width} × ${effectiveOutput.height}.`
                : effectiveOutput.constrainedBy === 'height'
                  ? `This photo is ${orientedDims.height} px tall, so the crop saves at ${effectiveOutput.width} × ${effectiveOutput.height}.`
                  : `This photo is ${orientedDims.width} × ${orientedDims.height}, so the crop saves at ${effectiveOutput.width} × ${effectiveOutput.height}.`
            : null;
    const customShapeDims = shapeIconDimensions(
        (parsedCustomW ?? effectiveOutput.width) / Math.max(1, parsedCustomH ?? effectiveOutput.height),
    );
    const showEdgeHandles = selection.kind === 'custom' && !aspectLocked;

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
                        // Full screen on phones (`frame:gdbwehzl12`), centered studio dialog on desktop (`frame:fc2xwsrfng`)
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

                    {/* Body: single scroll region on phones (`frame:gdbwehzl12`), 2-column split on desktop (`frame:fc2xwsrfng`) */}
                    <div className="flex min-h-0 flex-1 flex-col overflow-y-auto md:h-[496px] md:flex-row md:overflow-hidden">
                        {/* Left / Top Crop Canvas */}
                        <section
                            aria-label="Crop area"
                            className="flex shrink-0 flex-col border-b border-border md:min-w-0 md:flex-1 md:border-b-0 md:border-r"
                        >
                            <div className="grid h-[308px] place-items-center bg-subtle p-4 md:h-auto md:min-h-0 md:flex-1 md:p-6">
                                <div
                                    data-testid="crop-photo-stage"
                                    style={
                                        {
                                            '--crop-ar': String(imageAspect),
                                            aspectRatio: `${orientedDims.width} / ${orientedDims.height}`,
                                        } as React.CSSProperties
                                    }
                                    className="relative max-h-[264px] [width:min(342px,100%,calc(264px*var(--crop-ar)))] select-none md:max-h-[420px] md:[width:min(768px,100%,calc(420px*var(--crop-ar)))]"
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

                                    {/* Dimmed backdrop strictly outside the crop box */}
                                    <div
                                        aria-hidden="true"
                                        className="pointer-events-none absolute inset-0 overflow-hidden"
                                    >
                                        <div
                                            style={{
                                                left: `${cropRect.x * 100}%`,
                                                top: `${cropRect.y * 100}%`,
                                                width: `${cropRect.width * 100}%`,
                                                height: `${cropRect.height * 100}%`,
                                                boxShadow: '0 0 0 9999px rgb(27 27 31 / 0.62)',
                                            }}
                                            className="absolute"
                                        />
                                    </div>

                                    {/* Draggable & Keyboard-Accessible Crop Selection */}
                                    <div
                                        ref={cropBoxRef}
                                        tabIndex={0}
                                        role="slider"
                                        aria-label="Crop area"
                                        aria-valuemin={1}
                                        aria-valuemax={100}
                                        aria-valuenow={Math.round(cropRect.width * 100)}
                                        aria-valuetext={`${cropPxW} by ${cropPxH} pixels of the photo, ${Math.round(cropRect.x * 100)}% from left, ${Math.round(cropRect.y * 100)}% from top`}
                                        data-testid="crop-selection-box"
                                        onPointerDown={(e) => startDrag(e, 'move')}
                                        onPointerMove={handlePointerMove}
                                        onPointerUp={endDrag}
                                        onPointerCancel={endDrag}
                                        onKeyDown={handleCropKeyDown}
                                        style={{
                                            left: `${cropRect.x * 100}%`,
                                            top: `${cropRect.y * 100}%`,
                                            width: `${cropRect.width * 100}%`,
                                            height: `${cropRect.height * 100}%`,
                                        }}
                                        className="absolute cursor-grab touch-none shadow-[inset_0_0_0_1.5px_rgb(255_255_255),0_0_0_1px_rgb(27_27_31_/_0.45)] active:cursor-grabbing focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-border-focus"
                                    >
                                        {/* Rule-of-thirds grid */}
                                        <span
                                            aria-hidden="true"
                                            className="pointer-events-none absolute inset-y-0 left-1/3 w-px bg-white/55 shadow-[0_0_1px_rgb(27_27_31_/_0.4)]"
                                        />
                                        <span
                                            aria-hidden="true"
                                            className="pointer-events-none absolute inset-y-0 left-2/3 w-px bg-white/55 shadow-[0_0_1px_rgb(27_27_31_/_0.4)]"
                                        />
                                        <span
                                            aria-hidden="true"
                                            className="pointer-events-none absolute inset-x-0 top-1/3 h-px bg-white/55 shadow-[0_0_1px_rgb(27_27_31_/_0.4)]"
                                        />
                                        <span
                                            aria-hidden="true"
                                            className="pointer-events-none absolute inset-x-0 top-2/3 h-px bg-white/55 shadow-[0_0_1px_rgb(27_27_31_/_0.4)]"
                                        />

                                        {/* Corner resize handles (44px touch target on mobile, 28px hit target on desktop) */}
                                        {CORNER_HANDLES.map((h) => (
                                            <span
                                                key={h.id}
                                                role="presentation"
                                                aria-label={h.label}
                                                data-testid={`crop-handle-${h.id}`}
                                                onPointerDown={(e) => startDrag(e, 'resize', h.id)}
                                                onPointerMove={handlePointerMove}
                                                onPointerUp={endDrag}
                                                onPointerCancel={endDrag}
                                                className={cn(
                                                    'absolute grid h-11 w-11 -translate-x-1/2 -translate-y-1/2 place-items-center touch-none md:h-7 md:w-7',
                                                    h.posClass,
                                                    h.cursorClass,
                                                )}
                                            >
                                                <span className="h-[22px] w-[22px] rounded-[6px] bg-white shadow-[0_0_0_1.5px_rgb(27_27_31),0_1px_4px_rgb(27_27_31_/_0.4)] md:h-3 md:w-3 md:rounded-[3px]" />
                                            </span>
                                        ))}

                                        {/* Side handles appear when Custom lock is off so any side can be dragged freely */}
                                        {showEdgeHandles &&
                                            EDGE_HANDLES.map((h) => (
                                                <span
                                                    key={h.id}
                                                    role="presentation"
                                                    aria-label={h.label}
                                                    data-testid={`crop-handle-${h.id}`}
                                                    onPointerDown={(e) => startDrag(e, 'resize', h.id)}
                                                    onPointerMove={handlePointerMove}
                                                    onPointerUp={endDrag}
                                                    onPointerCancel={endDrag}
                                                    className={cn(
                                                        'absolute grid h-11 w-11 -translate-x-1/2 -translate-y-1/2 place-items-center touch-none md:h-7 md:w-7',
                                                        h.posClass,
                                                        h.cursorClass,
                                                    )}
                                                >
                                                    <span
                                                        className={cn(
                                                            'rounded-full bg-white shadow-[0_0_0_1.5px_rgb(27_27_31),0_1px_3px_rgb(27_27_31_/_0.4)]',
                                                            h.barClass,
                                                        )}
                                                    />
                                                </span>
                                            ))}
                                    </div>
                                </div>
                            </div>

                            {/* Desktop keyboard hints + Reset bar (`frame:fc2xwsrfng`) */}
                            <div className="hidden h-12 shrink-0 items-center gap-1 border-t border-border pl-6 pr-3 text-[12px] text-ink-secondary md:flex">
                                <Kbd className="min-w-5 justify-center">←</Kbd>
                                <Kbd className="min-w-5 justify-center">↑</Kbd>
                                <Kbd className="min-w-5 justify-center">↓</Kbd>
                                <Kbd className="min-w-5 justify-center">→</Kbd>
                                <span className="ml-1 mr-3.5">Move</span>
                                <Kbd className="min-w-5 justify-center">+</Kbd>
                                <Kbd className="min-w-5 justify-center">−</Kbd>
                                <span className="ml-1">Resize</span>
                                <Button
                                    type="button"
                                    variant="outline"
                                    size="sm"
                                    disabled={saving}
                                    onClick={handleResetCrop}
                                    className="ml-auto h-8 gap-1.5 px-2.5 text-[13px]"
                                >
                                    <RotateCcw className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />
                                    <span>Reset</span>
                                </Button>
                            </div>
                        </section>

                        {/* Right / Bottom Size Selector & File Name */}
                        <section
                            aria-label="Size and file"
                            className="flex shrink-0 flex-col px-4 pb-5 pt-3 md:w-[580px] md:overflow-y-auto md:px-6 md:pb-6 md:pt-5"
                        >
                            {/* Size options */}
                            <div
                                role="radiogroup"
                                aria-label="Crop size"
                                className={cn(
                                    'grid gap-x-3 md:gap-x-4',
                                    sitePresets.length > 0 ? 'grid-cols-2' : 'grid-cols-1',
                                )}
                            >
                                {sitePresets.length > 0 && (
                                    <div data-testid="crop-site-sizes" className="min-w-0">
                                        <h3 className="mb-1.5 text-[13px] font-semibold leading-5 text-ink">
                                            Sizes on this site
                                        </h3>
                                        <div className="max-h-[212px] space-y-0.5 overflow-y-auto pr-0.5 md:max-h-[216px]">
                                            {sitePresets.map((preset) => {
                                                const id = `site-${preset.name}`;
                                                const selected =
                                                    selection.kind === 'site' && selection.id === id;
                                                const eff = computeEffectiveCropOutputSize(
                                                    preset.width,
                                                    preset.height,
                                                    orientedDims.width,
                                                    orientedDims.height,
                                                );
                                                const iconDims = shapeIconDimensions(preset.aspect);
                                                return (
                                                    <button
                                                        key={id}
                                                        type="button"
                                                        role="radio"
                                                        aria-checked={selected}
                                                        data-testid={`crop-size-${id}`}
                                                        onClick={() =>
                                                            handleSelectSize({
                                                                kind: 'site',
                                                                id,
                                                                label: preset.label,
                                                                width: preset.width,
                                                                height: preset.height,
                                                            })
                                                        }
                                                        className={cn(
                                                            'flex min-h-[44px] w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-[13px] leading-[18px] transition-colors cursor-pointer focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-border-focus',
                                                            selected
                                                                ? 'bg-row-selected text-ink ring-[1.5px] ring-inset ring-signal-strong'
                                                                : 'text-ink hover:bg-subtle',
                                                        )}
                                                    >
                                                        <span className="grid w-[22px] shrink-0 place-items-center">
                                                            <span
                                                                style={{
                                                                    width: `${iconDims.width}px`,
                                                                    height: `${iconDims.height}px`,
                                                                }}
                                                                className={cn(
                                                                    'block rounded-[2px] border-[1.5px]',
                                                                    selected
                                                                        ? 'border-signal-strong bg-signal'
                                                                        : 'border-ink-muted',
                                                                )}
                                                            />
                                                        </span>
                                                        <span className="flex min-w-0 flex-1 flex-col md:flex-row md:items-center md:justify-between md:gap-1.5">
                                                            <span
                                                                className={cn(
                                                                    'truncate',
                                                                    selected
                                                                        ? 'font-semibold'
                                                                        : 'font-medium',
                                                                )}
                                                            >
                                                                {preset.label}
                                                            </span>
                                                            <span className="shrink-0 text-left md:text-right">
                                                                <span
                                                                    className={cn(
                                                                        'block whitespace-nowrap font-mono text-[11.5px] tabular-nums md:text-[12px]',
                                                                        selected
                                                                            ? 'text-ink'
                                                                            : 'text-ink-secondary',
                                                                    )}
                                                                >
                                                                    {preset.width} × {preset.height}
                                                                </span>
                                                                {eff.capped && (
                                                                    <span className="block whitespace-nowrap text-[11px] leading-4 text-ink-secondary">
                                                                        Saves at {eff.width} ×{' '}
                                                                        {eff.height}
                                                                    </span>
                                                                )}
                                                            </span>
                                                        </span>
                                                    </button>
                                                );
                                            })}
                                        </div>
                                    </div>
                                )}

                                <div data-testid="crop-common-sizes" className="min-w-0">
                                    <h3 className="mb-1.5 text-[13px] font-semibold leading-5 text-ink">
                                        Common sizes
                                    </h3>
                                    <div className="space-y-0.5">
                                        {COMMON_CROP_SIZES.map((common) => {
                                            const selected =
                                                selection.kind === 'common' &&
                                                selection.id === common.id;
                                            const eff = computeEffectiveCropOutputSize(
                                                common.width,
                                                common.height,
                                                orientedDims.width,
                                                orientedDims.height,
                                            );
                                            const iconDims = shapeIconDimensions(
                                                common.width / common.height,
                                            );
                                            return (
                                                <button
                                                    key={common.id}
                                                    type="button"
                                                    role="radio"
                                                    aria-checked={selected}
                                                    data-testid={`crop-size-${common.id}`}
                                                    onClick={() =>
                                                        handleSelectSize({
                                                            kind: 'common',
                                                            id: common.id,
                                                            label: common.label,
                                                            width: common.width,
                                                            height: common.height,
                                                        })
                                                    }
                                                    className={cn(
                                                        'flex min-h-[44px] w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-[13px] leading-[18px] transition-colors cursor-pointer focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-border-focus',
                                                        selected
                                                            ? 'bg-row-selected text-ink ring-[1.5px] ring-inset ring-signal-strong'
                                                            : 'text-ink hover:bg-subtle',
                                                    )}
                                                >
                                                    <span className="grid w-[22px] shrink-0 place-items-center">
                                                        <span
                                                            style={{
                                                                width: `${iconDims.width}px`,
                                                                height: `${iconDims.height}px`,
                                                            }}
                                                            className={cn(
                                                                'block rounded-[2px] border-[1.5px]',
                                                                selected
                                                                    ? 'border-signal-strong bg-signal'
                                                                    : 'border-ink-muted',
                                                            )}
                                                        />
                                                    </span>
                                                    <span className="flex min-w-0 flex-1 flex-col md:flex-row md:items-center md:justify-between md:gap-1.5">
                                                        <span
                                                            className={cn(
                                                                'truncate',
                                                                selected
                                                                    ? 'font-semibold'
                                                                    : 'font-medium',
                                                            )}
                                                        >
                                                            {common.label}
                                                        </span>
                                                        <span className="shrink-0 text-left md:text-right">
                                                            <span
                                                                className={cn(
                                                                    'block whitespace-nowrap font-mono text-[11.5px] tabular-nums md:text-[12px]',
                                                                    selected
                                                                        ? 'text-ink'
                                                                        : 'text-ink-secondary',
                                                                )}
                                                            >
                                                                {common.width} × {common.height}
                                                            </span>
                                                            {eff.capped && (
                                                                <span className="block whitespace-nowrap text-[11px] leading-4 text-ink-secondary">
                                                                    Saves at {eff.width} ×{' '}
                                                                    {eff.height}
                                                                </span>
                                                            )}
                                                        </span>
                                                    </span>
                                                </button>
                                            );
                                        })}
                                    </div>
                                </div>

                                {/* Custom size selector (`frame:fc2xwsrfng` & `frame:pla8u0szce`) */}
                                {selection.kind !== 'custom' ? (
                                    <button
                                        type="button"
                                        role="radio"
                                        aria-checked={false}
                                        data-testid="crop-size-custom"
                                        onClick={() => handleSelectSize({ kind: 'custom' })}
                                        className="col-span-full mt-1 flex min-h-[44px] w-full items-center gap-2.5 rounded-md px-2 text-left text-[13px] text-ink transition-colors hover:bg-subtle cursor-pointer focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-border-focus"
                                    >
                                        <span className="grid w-[26px] shrink-0 place-items-center">
                                            <span className="block h-[18px] w-[22px] rounded-[2px] border-[1.5px] border-dashed border-ink-muted" />
                                        </span>
                                        <span className="font-medium">Custom</span>
                                        <span className="ml-auto text-[12px] text-ink-secondary">
                                            Type your own width and height
                                        </span>
                                    </button>
                                ) : (
                                    <div
                                        data-testid="crop-size-custom-panel"
                                        className="col-span-full mt-1 rounded-md bg-row-selected p-2 ring-[1.5px] ring-inset ring-signal-strong"
                                    >
                                        <div className="flex flex-wrap items-center gap-2">
                                            <button
                                                type="button"
                                                role="radio"
                                                aria-checked={true}
                                                data-testid="crop-size-custom"
                                                onClick={() => handleSelectSize({ kind: 'custom' })}
                                                className="flex min-w-0 flex-1 items-center gap-2.5 text-left text-[13px] font-semibold text-ink cursor-pointer focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-border-focus"
                                            >
                                                <span className="grid w-[26px] shrink-0 place-items-center">
                                                    <span
                                                        style={{
                                                            width: `${customShapeDims.width}px`,
                                                            height: `${customShapeDims.height}px`,
                                                        }}
                                                        className="block rounded-[2px] border-[1.5px] border-signal-strong bg-signal"
                                                    />
                                                </span>
                                                <span>Custom</span>
                                            </button>

                                            <label className="flex h-11 w-[132px] items-center rounded-sm border border-border-strong bg-surface px-2.5 text-[13px] text-ink-secondary focus-within:outline-2 focus-within:outline-offset-2 focus-within:outline-border-focus md:h-9 md:w-[146px]">
                                                <span>Width</span>
                                                <input
                                                    type="text"
                                                    inputMode="numeric"
                                                    aria-label="Custom width in pixels"
                                                    aria-describedby={
                                                        customWarningText
                                                            ? 'crop-custom-warning'
                                                            : undefined
                                                    }
                                                    value={customWidthInput}
                                                    onChange={(e) =>
                                                        handleCustomDimensionChange(
                                                            'width',
                                                            e.target.value,
                                                        )
                                                    }
                                                    className="w-0 min-w-0 flex-1 bg-transparent pl-2 pr-1 text-right font-mono text-[13px] tabular-nums text-ink outline-none"
                                                />
                                                <span>px</span>
                                            </label>

                                            <button
                                                type="button"
                                                aria-pressed={aspectLocked}
                                                aria-label="Keep the shape"
                                                title={
                                                    aspectLocked
                                                        ? 'Shape locked — click to unlock'
                                                        : 'Shape unlocked — click to lock'
                                                }
                                                data-testid="crop-aspect-lock"
                                                onClick={handleToggleLock}
                                                className={cn(
                                                    'grid h-11 w-11 shrink-0 place-items-center rounded-sm border border-border-strong transition-colors md:h-8 md:w-8 cursor-pointer',
                                                    aspectLocked
                                                        ? 'bg-subtle text-ink'
                                                        : 'bg-surface text-ink-muted hover:text-ink',
                                                )}
                                            >
                                                {aspectLocked ? (
                                                    <Lock className="h-4 w-4" strokeWidth={1.75} aria-hidden="true" />
                                                ) : (
                                                    <Unlock className="h-4 w-4" strokeWidth={1.75} aria-hidden="true" />
                                                )}
                                            </button>

                                            <label className="flex h-11 w-[132px] items-center rounded-sm border border-border-strong bg-surface px-2.5 text-[13px] text-ink-secondary focus-within:outline-2 focus-within:outline-offset-2 focus-within:outline-border-focus md:h-9 md:w-[146px]">
                                                <span>Height</span>
                                                <input
                                                    type="text"
                                                    inputMode="numeric"
                                                    aria-label="Custom height in pixels"
                                                    aria-describedby={
                                                        customWarningText
                                                            ? 'crop-custom-warning'
                                                            : undefined
                                                    }
                                                    value={customHeightInput}
                                                    onChange={(e) =>
                                                        handleCustomDimensionChange(
                                                            'height',
                                                            e.target.value,
                                                        )
                                                    }
                                                    className="w-0 min-w-0 flex-1 bg-transparent pl-2 pr-1 text-right font-mono text-[13px] tabular-nums text-ink outline-none"
                                                />
                                                <span>px</span>
                                            </label>
                                        </div>

                                        {customInvalid && (
                                            <p
                                                role="alert"
                                                className="mt-1.5 flex items-center gap-1.5 text-[12px] font-medium text-danger md:ml-9"
                                            >
                                                <AlertTriangle
                                                    className="h-3.5 w-3.5 shrink-0"
                                                    aria-hidden="true"
                                                />
                                                <span>
                                                    Enter width and height between 1 and{' '}
                                                    {maxAllowedWidth} × {maxAllowedHeight} px.
                                                </span>
                                            </p>
                                        )}

                                        {customWarningText && (
                                            <p
                                                id="crop-custom-warning"
                                                data-testid="crop-custom-warning"
                                                className="mt-1.5 flex items-center gap-1.5 text-[12px] font-medium text-draft md:ml-9"
                                            >
                                                <AlertTriangle
                                                    className="h-3.5 w-3.5 shrink-0"
                                                    aria-hidden="true"
                                                />
                                                <span>{customWarningText}</span>
                                            </p>
                                        )}

                                        <p className="mt-1 text-[12px] leading-[18px] text-ink-secondary md:ml-9">
                                            {aspectLocked
                                                ? 'Unlock to drag any side of the crop and change the numbers freely.'
                                                : 'Drag any side of the crop to change width and height freely.'}
                                        </p>
                                    </div>
                                )}
                            </div>

                            {/* Never-enlarge note */}
                            <p
                                data-testid="crop-size-note"
                                className="mt-2 text-[12px] leading-[18px] text-ink-secondary"
                            >
                                {cappedSizeNames.length > 0
                                    ? `This photo is ${orientedDims.width} × ${orientedDims.height}. Crops are never enlarged, so ${formatNameList(cappedSizeNames)} ${cappedSizeNames.length === 1 ? 'saves' : 'save'} smaller.`
                                    : `This photo is ${orientedDims.width} × ${orientedDims.height}. Crops are never enlarged.`}
                            </p>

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
                                <AlertDialogTitle>Discard crop changes?</AlertDialogTitle>
                                <AlertDialogDescription>
                                    Your crop for{' '}
                                    <span className="font-medium text-ink">{asset.filename}</span>{' '}
                                    hasn&apos;t been saved yet.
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
                                >
                                    {saveLabel}
                                </AlertDialogAction>
                            )}
                        </div>
                    </AlertDialogFooter>
                </AlertDialogContent>
            </AlertDialog>
        </>
    );
}
