import * as React from 'react';
import {
    focalCropRectToImageStyle,
    projectFocalToPreviewPercent,
} from '@/lib/focalPoint';
import { cn } from '@/lib/utils';
import type { FocalPointPercent } from '@/types/media';

export interface FocalCropPreviewProps {
    src: string;
    alt?: string;
    srcWidth: number;
    srcHeight: number;
    targetAspect: number;
    focal: FocalPointPercent;
    /** Optional focal-point ring drawn at the projected coordinate inside the cropped frame. */
    showFocalMarker?: boolean;
    /** Render container-fitting (`object-contain`) mode for SVGs instead of focal cropping. */
    isSvg?: boolean;
    className?: string;
    imgTestId?: string;
    'aria-hidden'?: boolean;
}

/**
 * Renders a focal-cropped image preview using `computeFocalCropRect` (mirroring the server's
 * `stoke-media::compute_geometry` center-and-clamp math instead of CSS `object-position`).
 */
export function FocalCropPreview({
    src,
    alt = '',
    srcWidth,
    srcHeight,
    targetAspect,
    focal,
    showFocalMarker = false,
    isSvg = false,
    className,
    imgTestId,
    'aria-hidden': ariaHidden,
}: FocalCropPreviewProps) {
    const imgStyle = React.useMemo(
        () => focalCropRectToImageStyle(srcWidth, srcHeight, targetAspect, focal),
        [focal, srcHeight, srcWidth, targetAspect],
    );

    const markerPos = React.useMemo(
        () =>
            showFocalMarker && !isSvg
                ? projectFocalToPreviewPercent(srcWidth, srcHeight, targetAspect, focal)
                : null,
        [focal, isSvg, showFocalMarker, srcHeight, srcWidth, targetAspect],
    );

    return (
        <div
            style={{ aspectRatio: String(targetAspect) }}
            className={cn(
                'relative overflow-hidden rounded-sm border border-border bg-subtle',
                className,
            )}
        >
            {isSvg ? (
                <img
                    src={src}
                    alt={alt}
                    aria-hidden={ariaHidden}
                    draggable={false}
                    data-testid={imgTestId}
                    className="h-full w-full object-contain p-4"
                />
            ) : (
                <img
                    src={src}
                    alt={alt}
                    aria-hidden={ariaHidden}
                    draggable={false}
                    data-testid={imgTestId}
                    style={imgStyle}
                    className="block select-none"
                />
            )}

            {markerPos && (
                <span
                    aria-hidden="true"
                    data-testid="details-focal-marker"
                    style={{ left: `${markerPos.x}%`, top: `${markerPos.y}%` }}
                    className="pointer-events-none absolute h-[22px] w-[22px] -translate-x-1/2 -translate-y-1/2 rounded-full border-2 border-white bg-ink/10 shadow-[0_0_0_1px_rgb(27_27_31_/_0.45)]"
                >
                    <span className="absolute left-1/2 top-1/2 h-1.5 w-1.5 -translate-x-1/2 -translate-y-1/2 rounded-full bg-white shadow-[0_0_0_1px_rgb(27_27_31_/_0.4)]" />
                </span>
            )}
        </div>
    );
}
