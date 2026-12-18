import type { FocalPointPercent } from '@/types/media';

export const DEFAULT_FOCAL_POINT_PERCENT: FocalPointPercent = { x: 50, y: 50 };

/**
 * Clamps a focal coordinate strictly within `0..=100` and rounds to 1 decimal place
 * (falling back to `50` on non-finite input).
 */
export function clampFocalPercent(value: number): number {
    if (!Number.isFinite(value)) return 50;
    const clamped = Math.max(0, Math.min(100, value));
    return Math.round(clamped * 10) / 10;
}

/**
 * Clamps a `{ x, y }` focal point pair strictly within `0..=100`.
 */
export function clampFocalPoint(point: FocalPointPercent): FocalPointPercent {
    return {
        x: clampFocalPercent(point.x),
        y: clampFocalPercent(point.y),
    };
}

/**
 * Converts a pointer `(clientX, clientY)` position over an image's bounding rectangle
 * into clamped `0..=100` focal point percentages.
 */
export function pointerToFocalPercent(
    clientX: number,
    clientY: number,
    rect: Pick<DOMRect, 'left' | 'top' | 'width' | 'height'>,
): FocalPointPercent {
    if (rect.width <= 0 || rect.height <= 0) {
        return { ...DEFAULT_FOCAL_POINT_PERCENT };
    }
    const rawX = ((clientX - rect.left) / rect.width) * 100;
    const rawY = ((clientY - rect.top) / rect.height) * 100;
    return clampFocalPoint({ x: rawX, y: rawY });
}

/**
 * Converts a percentage focal point (`0..=100`) to CSS `object-position` string (`"50% 46%"`).
 */
export function focalToObjectPosition(point: FocalPointPercent): string {
    const safe = clampFocalPoint(point);
    return `${safe.x}% ${safe.y}%`;
}

/**
 * Converts a percentage focal point (`0..=100`) to normalized `[0.0..=1.0, 0.0..=1.0]`
 * matching `stoke-media`'s `.meta/*.yaml` sidecar format.
 */
export function focalPercentToNormalized(point: FocalPointPercent): [number, number] {
    const safe = clampFocalPoint(point);
    return [
        Math.round((safe.x / 100) * 10000) / 10000,
        Math.round((safe.y / 100) * 10000) / 10000,
    ];
}

/**
 * Converts normalized `[0.0..=1.0, 0.0..=1.0]` focal coordinates to `0..=100` percentages.
 */
export function focalNormalizedToPercent(coords: readonly [number, number]): FocalPointPercent {
    return clampFocalPoint({
        x: (coords[0] ?? 0.5) * 100,
        y: (coords[1] ?? 0.5) * 100,
    });
}

/**
 * Formats focal point percentages as shown in Paraframe `frame:su27jj6i0z` (`"50% · 46%"`).
 */
export function formatFocalLabel(point: FocalPointPercent): string {
    const safe = clampFocalPoint(point);
    return `${Math.round(safe.x)}% · ${Math.round(safe.y)}%`;
}

/**
 * Computes exact focal-cropped viewport offsets `(offsetX, offsetY, cropW, cropH)` for a
 * given source image `(srcW, srcH)` rendered inside a target aspect ratio (`targetAspect = w/h`),
 * mirroring `stoke-media`'s `fit: cover` focal-point centering math.
 */
export function computeFocalCropRect(
    srcWidth: number,
    srcHeight: number,
    targetAspect: number,
    focal: FocalPointPercent,
): { x: number; y: number; width: number; height: number } {
    if (srcWidth <= 0 || srcHeight <= 0 || targetAspect <= 0) {
        return { x: 0, y: 0, width: Math.max(0, srcWidth), height: Math.max(0, srcHeight) };
    }
    const safe = clampFocalPoint(focal);
    const fx = safe.x / 100;
    const fy = safe.y / 100;
    const srcAspect = srcWidth / srcHeight;

    let cropWidth = srcWidth;
    let cropHeight = srcHeight;
    if (srcAspect > targetAspect) {
        cropWidth = srcHeight * targetAspect;
    } else {
        cropHeight = srcWidth / targetAspect;
    }

    const maxX = Math.max(0, srcWidth - cropWidth);
    const maxY = Math.max(0, srcHeight - cropHeight);
    const x = Math.max(0, Math.min(maxX, fx * srcWidth - cropWidth / 2));
    const y = Math.max(0, Math.min(maxY, fy * srcHeight - cropHeight / 2));

    return {
        x: Math.round(x),
        y: Math.round(y),
        width: Math.round(cropWidth),
        height: Math.round(cropHeight),
    };
}

/**
 * Formats byte count into compact human-readable label (`"1.4 MB"`, `"612 KB"`).
 */
export function formatAssetBytes(bytes: number): string {
    if (bytes < 1024) return `${bytes} B`;
    if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`;
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}
