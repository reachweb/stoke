import type * as React from 'react';
import type { SharedMediaPreset } from '@/types/inertia';
import type { AssetItemDto, CropRectFraction, FocalPointPercent } from '@/types/media';

export const DEFAULT_FOCAL_POINT_PERCENT: FocalPointPercent = { x: 50, y: 50 };

export interface FocalShapePreset {
    id: string;
    label: string;
    ratioLabel: string;
    aspect: number;
}

export interface SiteCoverPreset {
    name: string;
    label: string;
    width: number;
    height: number;
    aspect: number;
}

export interface CommonCropSize {
    id: string;
    label: string;
    width: number;
    height: number;
}

export const COMMON_FOCAL_SHAPES: readonly FocalShapePreset[] = [
    { id: 'portrait', label: 'Portrait', ratioLabel: '4:5', aspect: 4 / 5 },
    { id: 'story', label: 'Story', ratioLabel: '9:16', aspect: 9 / 16 },
    { id: 'banner', label: 'Banner', ratioLabel: '21:9', aspect: 21 / 9 },
];

export const COMMON_CROP_SIZES: readonly CommonCropSize[] = [
    { id: 'common-square', label: 'Square', width: 1080, height: 1080 },
    { id: 'common-portrait', label: 'Portrait', width: 1080, height: 1350 },
    { id: 'common-story', label: 'Story', width: 1080, height: 1920 },
    { id: 'common-landscape', label: 'Landscape', width: 1200, height: 800 },
];

export type CropResizeHandle = 'nw' | 'ne' | 'sw' | 'se' | 'n' | 's' | 'e' | 'w';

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
 * Formats focal point percentages as shown in the Focal point dialog (`"46% · 40%"`).
 */
export function formatFocalLabel(point: FocalPointPercent): string {
    const safe = clampFocalPoint(point);
    return `${Math.round(safe.x)}% · ${Math.round(safe.y)}%`;
}

/**
 * Computes exact focal-cropped viewport offsets `(x, y, width, height)` for a
 * given source image `(srcWidth, srcHeight)` rendered inside a target aspect ratio (`targetAspect = w/h`),
 * mirroring `stoke-media`'s `compute_geometry` (`fit: cover`) focal-point centering math.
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
 * Converts `computeFocalCropRect` output into absolute CSS positioning for an `<img>`
 * inside a `position: relative; overflow: hidden` box with `aspect-ratio: targetAspect`.
 *
 * Matches the server's `compute_geometry` center-and-clamp math instead of CSS `object-position`.
 */
export function focalCropRectToImageStyle(
    srcWidth: number,
    srcHeight: number,
    targetAspect: number,
    focal: FocalPointPercent,
): React.CSSProperties {
    const safeW = srcWidth > 0 ? srcWidth : 1000;
    const safeH = srcHeight > 0 ? srcHeight : 1000;
    const rect = computeFocalCropRect(safeW, safeH, targetAspect, focal);
    const cropW = Math.max(1, rect.width);
    const cropH = Math.max(1, rect.height);

    const widthPct = (safeW / cropW) * 100;
    const heightPct = (safeH / cropH) * 100;
    const rawLeftPct = -(rect.x / cropW) * 100;
    const rawTopPct = -(rect.y / cropH) * 100;
    const leftPct = Math.max(100 - widthPct, Math.min(0, rawLeftPct));
    const topPct = Math.max(100 - heightPct, Math.min(0, rawTopPct));

    return {
        position: 'absolute',
        maxWidth: 'none',
        maxHeight: 'none',
        width: `${widthPct.toFixed(4)}%`,
        height: `${heightPct.toFixed(4)}%`,
        left: `${leftPct.toFixed(4)}%`,
        top: `${topPct.toFixed(4)}%`,
    };
}

/**
 * Projects a source focal point (`0..=100%`) into its visible `(x%, y%)` position inside a
 * `computeFocalCropRect`-cropped preview frame so the focal marker sits on the true subject.
 */
export function projectFocalToPreviewPercent(
    srcWidth: number,
    srcHeight: number,
    targetAspect: number,
    focal: FocalPointPercent,
): FocalPointPercent {
    const safe = clampFocalPoint(focal);
    if (srcWidth <= 0 || srcHeight <= 0 || targetAspect <= 0) {
        return safe;
    }
    const rect = computeFocalCropRect(srcWidth, srcHeight, targetAspect, safe);
    const cropW = Math.max(1, rect.width);
    const cropH = Math.max(1, rect.height);
    const x = (((safe.x / 100) * srcWidth - rect.x) / cropW) * 100;
    const y = (((safe.y / 100) * srcHeight - rect.y) / cropH) * 100;
    return clampFocalPoint({ x, y });
}

/**
 * Reconciles sidecar `(assetWidth, assetHeight)` with the browser's EXIF-oriented
 * `(naturalWidth, naturalHeight)` so rotated phone photos with unrotated sidecar metadata
 * still display and crop using the true upright dimensions.
 */
export function resolveOrientedDimensions(
    assetWidth: number | null | undefined,
    assetHeight: number | null | undefined,
    naturalWidth?: number | null,
    naturalHeight?: number | null,
): { width: number; height: number } {
    const hasAsset =
        typeof assetWidth === 'number' &&
        assetWidth > 0 &&
        typeof assetHeight === 'number' &&
        assetHeight > 0;
    const hasNatural =
        typeof naturalWidth === 'number' &&
        naturalWidth > 0 &&
        typeof naturalHeight === 'number' &&
        naturalHeight > 0;

    if (hasAsset) {
        if (hasNatural && assetWidth !== assetHeight) {
            const rawRatio = assetWidth / assetHeight;
            const swappedRatio = assetHeight / assetWidth;
            const natRatio = naturalWidth / naturalHeight;
            const rawErr = Math.abs(Math.log(natRatio / rawRatio));
            const swappedErr = Math.abs(Math.log(natRatio / swappedRatio));
            if (swappedErr + 0.05 < rawErr) {
                return { width: assetHeight, height: assetWidth };
            }
        }
        return { width: assetWidth, height: assetHeight };
    }

    if (hasNatural) {
        return { width: naturalWidth, height: naturalHeight };
    }

    return { width: 1000, height: 1000 };
}

/**
 * Returns `true` only for JPEG, PNG, and WebP assets (the raster formats supported by Crop).
 * Hides Crop for SVG, GIF, AVIF, and non-images.
 */
export function isCroppableRasterAsset(
    asset: Pick<AssetItemDto, 'mimeType' | 'isSvg'> | null | undefined,
): boolean {
    if (!asset || asset.isSvg) return false;
    const mime = asset.mimeType.split(';')[0]?.trim().toLowerCase() ?? '';
    return mime === 'image/jpeg' || mime === 'image/png' || mime === 'image/webp';
}

/**
 * Returns `true` only for raster images that support focal-point cropping (never SVG or documents).
 */
export function isFocalPointSupported(
    asset: Pick<AssetItemDto, 'isRaster' | 'isSvg'> | null | undefined,
): boolean {
    return Boolean(asset && asset.isRaster && !asset.isSvg);
}

const UPPERCASE_PRESET_TOKENS = new Set(['og', 'seo', 'hd', 'uhd', '4k', 'rss']);

/**
 * Formats a `config/stoke.yaml` preset key (`hero`, `og`, `blog_card`) into a clean UI label.
 */
export function formatPresetLabel(name: string): string {
    const cleaned = name.trim().replace(/[-_]+/g, ' ');
    if (!cleaned) return name;
    const parts = cleaned.split(/\s+/).map((word, index) => {
        const lower = word.toLowerCase();
        if (UPPERCASE_PRESET_TOKENS.has(lower)) {
            return lower.toUpperCase();
        }
        return index === 0 ? lower.charAt(0).toUpperCase() + lower.slice(1) : lower;
    });
    return parts.join(' ');
}

/**
 * Filters configured `config/stoke.yaml` media presets to those that have both a width and a
 * height and crop to fill (`fit === 'cover'`), preserving config order.
 */
export function filterCoverPresets(
    presets: readonly SharedMediaPreset[] | null | undefined,
): SiteCoverPreset[] {
    if (!presets || presets.length === 0) return [];
    const out: SiteCoverPreset[] = [];
    for (const preset of presets) {
        if (
            preset.fit === 'cover' &&
            typeof preset.width === 'number' &&
            preset.width > 0 &&
            typeof preset.height === 'number' &&
            preset.height > 0
        ) {
            out.push({
                name: preset.name,
                label: formatPresetLabel(preset.name),
                width: preset.width,
                height: preset.height,
                aspect: preset.width / preset.height,
            });
        }
    }
    return out;
}

export interface EffectiveCropOutput {
    width: number;
    height: number;
    capped: boolean;
    constrainedBy: 'width' | 'height' | 'both' | null;
}

/**
 * Computes the actual output pixel dimensions that will be saved without ever enlarging past
 * `(imageWidth, imageHeight)`.
 */
export function computeEffectiveCropOutputSize(
    requestedWidth: number,
    requestedHeight: number,
    imageWidth: number,
    imageHeight: number,
): EffectiveCropOutput {
    const safeImgW = Math.max(1, Math.round(imageWidth));
    const safeImgH = Math.max(1, Math.round(imageHeight));
    const reqW = Math.max(1, Math.round(requestedWidth));
    const reqH = Math.max(1, Math.round(requestedHeight));

    if (reqW <= safeImgW && reqH <= safeImgH) {
        return { width: reqW, height: reqH, capped: false, constrainedBy: null };
    }

    const scaleX = safeImgW / reqW;
    const scaleY = safeImgH / reqH;
    const scale = Math.min(scaleX, scaleY);
    const width = Math.max(1, Math.min(safeImgW, Math.round(reqW * scale)));
    const height = Math.max(1, Math.min(safeImgH, Math.round(reqH * scale)));

    let constrainedBy: 'width' | 'height' | 'both';
    if (Math.abs(scaleX - scaleY) < 1e-6) {
        constrainedBy = 'both';
    } else if (scaleX < scaleY) {
        constrainedBy = 'width';
    } else {
        constrainedBy = 'height';
    }

    return { width, height, capped: true, constrainedBy };
}

/**
 * Computes the largest crop rectangle of `targetAspect` fitting inside `(imageWidth, imageHeight)`,
 * centered on `focal` and clamped to `[0, 1]`.
 */
export function computeInitialCropRect(
    imageWidth: number,
    imageHeight: number,
    targetAspect: number,
    focal: FocalPointPercent,
): CropRectFraction {
    if (imageWidth <= 0 || imageHeight <= 0 || targetAspect <= 0) {
        return { x: 0, y: 0, width: 1, height: 1 };
    }
    const safe = clampFocalPoint(focal);
    const fx = safe.x / 100;
    const fy = safe.y / 100;
    const imgAspect = imageWidth / imageHeight;

    let normW = 1;
    let normH = 1;
    if (imgAspect > targetAspect) {
        normW = Math.min(1, targetAspect / imgAspect);
    } else {
        normH = Math.min(1, imgAspect / targetAspect);
    }

    const x = Math.max(0, Math.min(1 - normW, fx - normW / 2));
    const y = Math.max(0, Math.min(1 - normH, fy - normH / 2));
    return { x, y, width: normW, height: normH };
}

/**
 * Moves a crop rectangle by `(dx, dy)` in normalized `0..=1` units, clamped inside the image.
 */
export function moveCropRect(rect: CropRectFraction, dx: number, dy: number): CropRectFraction {
    const width = Math.max(0, Math.min(1, rect.width));
    const height = Math.max(0, Math.min(1, rect.height));
    return {
        x: Math.max(0, Math.min(1 - width, rect.x + dx)),
        y: Math.max(0, Math.min(1 - height, rect.y + dy)),
        width,
        height,
    };
}

/**
 * Resizes a crop rectangle while preserving `targetAspect`, anchoring the opposite corner,
 * staying inside `[0, 1]`, and never shrinking below `(minWidthPx, minHeightPx)`.
 */
export function resizeCropRectLocked(
    rect: CropRectFraction,
    handle: 'nw' | 'ne' | 'sw' | 'se',
    pointerX: number,
    pointerY: number,
    imageWidth: number,
    imageHeight: number,
    targetAspect: number,
    minWidthPx: number,
    minHeightPx: number,
): CropRectFraction {
    if (imageWidth <= 0 || imageHeight <= 0 || targetAspect <= 0) {
        return rect;
    }

    const px = Math.max(0, Math.min(1, pointerX));
    const py = Math.max(0, Math.min(1, pointerY));

    const anchorX = handle === 'nw' || handle === 'sw' ? rect.x + rect.width : rect.x;
    const anchorY = handle === 'nw' || handle === 'ne' ? rect.y + rect.height : rect.y;

    const maxAvailW = handle === 'nw' || handle === 'sw' ? anchorX : 1 - anchorX;
    const maxAvailH = handle === 'nw' || handle === 'ne' ? anchorY : 1 - anchorY;

    const maxPxW = maxAvailW * imageWidth;
    const maxPxH = maxAvailH * imageHeight;
    const maxByBoxW = Math.min(maxPxW, maxPxH * targetAspect);

    const minPxW = Math.min(maxByBoxW, Math.max(1, minWidthPx, minHeightPx * targetAspect));

    const desiredPxW = Math.abs(px - anchorX) * imageWidth;
    const desiredPxH = Math.abs(py - anchorY) * imageHeight;
    const candidateW = Math.max(desiredPxW, desiredPxH * targetAspect);

    const finalPxW = Math.max(minPxW, Math.min(maxByBoxW, candidateW));
    const finalPxH = finalPxW / targetAspect;

    const normW = Math.min(1, finalPxW / imageWidth);
    const normH = Math.min(1, finalPxH / imageHeight);

    const x = handle === 'nw' || handle === 'sw' ? anchorX - normW : anchorX;
    const y = handle === 'nw' || handle === 'ne' ? anchorY - normH : anchorY;

    return {
        x: Math.max(0, Math.min(1 - normW, x)),
        y: Math.max(0, Math.min(1 - normH, y)),
        width: normW,
        height: normH,
    };
}

/**
 * Resizes a crop rectangle freely from any corner or edge handle (used when Custom lock is OFF).
 */
export function resizeCropRectFree(
    rect: CropRectFraction,
    handle: CropResizeHandle,
    pointerX: number,
    pointerY: number,
    imageWidth: number,
    imageHeight: number,
): CropRectFraction {
    if (imageWidth <= 0 || imageHeight <= 0) {
        return rect;
    }

    const px = Math.max(0, Math.min(1, pointerX));
    const py = Math.max(0, Math.min(1, pointerY));
    const minNormW = Math.min(1, Math.min(16, imageWidth) / imageWidth);
    const minNormH = Math.min(1, Math.min(16, imageHeight) / imageHeight);

    let left = rect.x;
    let right = rect.x + rect.width;
    let top = rect.y;
    let bottom = rect.y + rect.height;

    if (handle.includes('w')) {
        left = Math.max(0, Math.min(right - minNormW, px));
    }
    if (handle.includes('e')) {
        right = Math.min(1, Math.max(left + minNormW, px));
    }
    if (handle.includes('n')) {
        top = Math.max(0, Math.min(bottom - minNormH, py));
    }
    if (handle.includes('s')) {
        bottom = Math.min(1, Math.max(top + minNormH, py));
    }

    return {
        x: left,
        y: top,
        width: right - left,
        height: bottom - top,
    };
}

/**
 * Grows or shrinks a crop rectangle around its center (used for keyboard `+` and `-` resize).
 *
 * `deltaFraction` > 0 grows the crop; < 0 shrinks it. Respects `lockedAspect` when non-null
 * and never shrinks below `(minWidthPx, minHeightPx)`.
 */
export function resizeCropRectByDelta(
    rect: CropRectFraction,
    deltaFraction: number,
    imageWidth: number,
    imageHeight: number,
    lockedAspect: number | null,
    minWidthPx: number,
    minHeightPx: number,
): CropRectFraction {
    if (imageWidth <= 0 || imageHeight <= 0) return rect;

    const centerX = rect.x + rect.width / 2;
    const centerY = rect.y + rect.height / 2;

    if (lockedAspect && lockedAspect > 0) {
        const maxPxW = Math.min(imageWidth, imageHeight * lockedAspect);
        const minPxW = Math.min(maxPxW, Math.max(1, minWidthPx, minHeightPx * lockedAspect));
        const currentPxW = rect.width * imageWidth;
        const nextPxW = Math.max(
            minPxW,
            Math.min(maxPxW, currentPxW + deltaFraction * imageWidth),
        );
        const nextPxH = nextPxW / lockedAspect;
        const normW = Math.min(1, nextPxW / imageWidth);
        const normH = Math.min(1, nextPxH / imageHeight);
        return {
            x: Math.max(0, Math.min(1 - normW, centerX - normW / 2)),
            y: Math.max(0, Math.min(1 - normH, centerY - normH / 2)),
            width: normW,
            height: normH,
        };
    }

    const minNormW = Math.min(1, Math.max(1, minWidthPx) / imageWidth);
    const minNormH = Math.min(1, Math.max(1, minHeightPx) / imageHeight);
    const nextW = Math.max(minNormW, Math.min(1, rect.width + deltaFraction));
    const nextH = Math.max(minNormH, Math.min(1, rect.height + deltaFraction));
    return {
        x: Math.max(0, Math.min(1 - nextW, centerX - nextW / 2)),
        y: Math.max(0, Math.min(1 - nextH, centerY - nextH / 2)),
        width: nextW,
        height: nextH,
    };
}

/**
 * Builds the default filename stem for a crop: `<original-stem>-<width>x<height>`.
 */
export function buildDefaultCropStem(
    originalFilename: string,
    outputWidth: number,
    outputHeight: number,
): string {
    const dot = originalFilename.lastIndexOf('.');
    const base = dot > 0 ? originalFilename.slice(0, dot) : originalFilename;
    return `${base}-${Math.round(outputWidth)}x${Math.round(outputHeight)}`;
}

/**
 * Resolves the fixed file extension (`.jpg`, `.jpeg`, `.png`, `.webp`) and human format label
 * (`JPEG`, `PNG`, `WebP`) for a croppable raster asset.
 */
export function cropExtensionAndFormat(
    asset: Pick<AssetItemDto, 'filename' | 'mimeType'>,
): { ext: string; formatLabel: string } {
    const mime = asset.mimeType.split(';')[0]?.trim().toLowerCase() ?? '';
    if (mime === 'image/png') {
        return { ext: '.png', formatLabel: 'PNG' };
    }
    if (mime === 'image/webp') {
        return { ext: '.webp', formatLabel: 'WebP' };
    }
    const lowerName = asset.filename.toLowerCase();
    return {
        ext: lowerName.endsWith('.jpeg') ? '.jpeg' : '.jpg',
        formatLabel: 'JPEG',
    };
}

/**
 * Returns a human-readable asset type label for Details sidebars/slideouts (`"JPEG image"`).
 */
export function friendlyAssetTypeLabel(mimeType: string): string {
    const mime = mimeType.split(';')[0]?.trim().toLowerCase() ?? '';
    switch (mime) {
        case 'image/jpeg':
            return 'JPEG image';
        case 'image/png':
            return 'PNG image';
        case 'image/webp':
            return 'WebP image';
        case 'image/gif':
            return 'GIF image';
        case 'image/avif':
            return 'AVIF image';
        case 'image/svg+xml':
            return 'SVG image';
        case 'application/pdf':
            return 'PDF document';
        default:
            return mimeType || 'File';
    }
}

/**
 * Computes proportional pixel width & height for small shape preview icons in the Crop dialog.
 */
export function shapeIconDimensions(
    aspect: number,
    maxSide = 26,
    minSide = 12,
): { width: number; height: number } {
    if (!Number.isFinite(aspect) || aspect <= 0) {
        return { width: 18, height: 18 };
    }
    if (Math.abs(aspect - 1) < 0.05) {
        return { width: 18, height: 18 };
    }
    if (aspect > 1) {
        const width = maxSide;
        const height = Math.max(minSide, Math.round(maxSide / aspect));
        return { width, height };
    }
    const height = maxSide;
    const width = Math.max(minSide, Math.round(maxSide * aspect));
    return { width, height };
}

/**
 * Formats byte count into compact human-readable label (`"1.4 MB"`, `"612 KB"`).
 */
export function formatAssetBytes(bytes: number): string {
    if (bytes < 1024) return `${bytes} B`;
    if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`;
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}
