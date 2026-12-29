import * as React from 'react';
import { Image as ImageIcon, RotateCcw } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { Kbd } from '@/components/ui/kbd';
import type { CropResizeHandle } from '@/lib/focalPoint';
import { cn } from '@/lib/utils';
import type { CropRectFraction } from '@/types/media';

const CORNER_HANDLES: ReadonlyArray<{
    id: 'nw' | 'ne' | 'sw' | 'se';
    posClass: string;
    cursorClass: string;
}> = [
    { id: 'nw', posClass: 'left-0 top-0', cursorClass: 'cursor-nwse-resize' },
    { id: 'ne', posClass: 'left-full top-0', cursorClass: 'cursor-nesw-resize' },
    { id: 'sw', posClass: 'left-0 top-full', cursorClass: 'cursor-nesw-resize' },
    { id: 'se', posClass: 'left-full top-full', cursorClass: 'cursor-nwse-resize' },
];

const EDGE_HANDLES: ReadonlyArray<{
    id: 'n' | 's' | 'e' | 'w';
    posClass: string;
    cursorClass: string;
    barClass: string;
}> = [
    { id: 'n', posClass: 'left-1/2 top-0', cursorClass: 'cursor-ns-resize', barClass: 'h-1.5 w-6' },
    { id: 's', posClass: 'left-1/2 top-full', cursorClass: 'cursor-ns-resize', barClass: 'h-1.5 w-6' },
    { id: 'w', posClass: 'left-0 top-1/2', cursorClass: 'cursor-ew-resize', barClass: 'h-6 w-1.5' },
    { id: 'e', posClass: 'left-full top-1/2', cursorClass: 'cursor-ew-resize', barClass: 'h-6 w-1.5' },
];

export interface CropCanvasProps {
    previewSrc: string | null;
    altText: string;
    orientedDims: { width: number; height: number };
    cropRect: CropRectFraction;
    showEdgeHandles: boolean;
    saving: boolean;
    imgRef: React.RefObject<HTMLImageElement | null>;
    cropBoxRef: React.RefObject<HTMLDivElement | null>;
    onImageNaturalLoad: (width: number, height: number) => void;
    onStartDrag: (
        event: React.PointerEvent<HTMLElement>,
        mode: 'move' | 'resize',
        handle?: CropResizeHandle,
    ) => void;
    onPointerMove: (event: React.PointerEvent<HTMLElement>) => void;
    onEndDrag: (event: React.PointerEvent<HTMLElement>) => void;
    onKeyDown: (event: React.KeyboardEvent<HTMLDivElement>) => void;
    onReset: () => void;
}

/**
 * Interactive crop stage rendered inside `CropImageDialog` (`frame:fc2xwsrfng`, `frame:gdbwehzl12`).
 *
 * Keyboard move/resize is announced via the focusable `role="slider"` crop box; pointer-only corner
 * and edge handles are marked `aria-hidden="true"` to keep the accessibility tree valid and concise.
 */
export function CropCanvas({
    previewSrc,
    altText,
    orientedDims,
    cropRect,
    showEdgeHandles,
    saving,
    imgRef,
    cropBoxRef,
    onImageNaturalLoad,
    onStartDrag,
    onPointerMove,
    onEndDrag,
    onKeyDown,
    onReset,
}: CropCanvasProps) {
    const imageAspect = orientedDims.width / Math.max(1, orientedDims.height);
    const cropPxW = Math.max(1, Math.round(cropRect.width * orientedDims.width));
    const cropPxH = Math.max(1, Math.round(cropRect.height * orientedDims.height));

    return (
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
                            alt={altText}
                            draggable={false}
                            onLoad={(event) => {
                                const target = event.currentTarget;
                                if (target.naturalWidth > 0 && target.naturalHeight > 0) {
                                    onImageNaturalLoad(target.naturalWidth, target.naturalHeight);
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
                        onPointerDown={(e) => onStartDrag(e, 'move')}
                        onPointerMove={onPointerMove}
                        onPointerUp={onEndDrag}
                        onPointerCancel={onEndDrag}
                        onKeyDown={onKeyDown}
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
                                aria-hidden="true"
                                data-testid={`crop-handle-${h.id}`}
                                onPointerDown={(e) => onStartDrag(e, 'resize', h.id)}
                                onPointerMove={onPointerMove}
                                onPointerUp={onEndDrag}
                                onPointerCancel={onEndDrag}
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
                                    aria-hidden="true"
                                    data-testid={`crop-handle-${h.id}`}
                                    onPointerDown={(e) => onStartDrag(e, 'resize', h.id)}
                                    onPointerMove={onPointerMove}
                                    onPointerUp={onEndDrag}
                                    onPointerCancel={onEndDrag}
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
                    onClick={onReset}
                    className="ml-auto h-8 gap-1.5 px-2.5 text-[13px]"
                >
                    <RotateCcw className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />
                    <span>Reset</span>
                </Button>
            </div>
        </section>
    );
}
