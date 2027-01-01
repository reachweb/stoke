/**
 * TypeScript mirror of Stoke CMS Control Panel Asset Manager, Media Picker,
 * and Focal Point wire contracts (`src/http/handlers/cp/assets.rs`, `T4.10`).
 */

import type { AudioTranscriptSegmentDto } from '@/types/ai';

export interface AssetBacklink {
    id: string;
    kind: 'entry' | 'term' | 'global' | 'navigation' | string;
    title: string;
    contextLabel: string;
    status?: string | null;
    url?: string | null;
}

export interface FocalPointPercent {
    /** Horizontal focal coordinate clamped to `0..=100` percent. */
    x: number;
    /** Vertical focal coordinate clamped to `0..=100` percent. */
    y: number;
}

export interface AssetItemDto {
    path: string;
    filename: string;
    folder: string;
    disk: string;
    /** Primary insert/public URL (aspect-preserving signed WebP for raster images). */
    url: string;
    /** Fast thumbnail URL (`/img/thumb/...` for raster images, sandboxed URL for SVGs). */
    thumbUrl?: string | null;
    /** Aspect-preserving high-res preview URL for Details & Focal Point Editor. */
    previewUrl?: string | null;
    /** Authenticated CP raw download URL (`?download=1`). */
    downloadUrl: string;
    mimeType: string;
    category: 'image' | 'document' | 'video' | 'audio' | 'other' | string;
    isImage: boolean;
    isRaster: boolean;
    isSvg: boolean;
    size: number;
    sizeLabel: string;
    width?: number | null;
    height?: number | null;
    dimensions?: string | null;
    alt?: string | null;
    altBySite?: Record<string, string> | null;
    caption?: string | null;
    credit?: string | null;
    missingAlt: boolean;
    focalPoint: FocalPointPercent;
    focalPointNormalized: [number, number];
    transcript?: string | null;
    transcriptSegments?: AudioTranscriptSegmentDto[] | null;
    updatedAt?: string | null;
    updatedLabel: string;
    backlinkCount: number;
    backlinks: AssetBacklink[];
}

export interface AssetFolderNode {
    path: string;
    name: string;
    depth: number;
    directCount: number;
    totalCount: number;
    children: AssetFolderNode[];
}

export interface AssetFilters {
    folder: string;
    q: string;
    mime: string;
    sort: 'newest' | 'oldest' | 'name' | 'size' | string;
    select?: string | null;
    recursive?: boolean;
}

export interface AssetPermissions {
    canUpload: boolean;
    canEdit: boolean;
    canDelete: boolean;
    canCreateFolder: boolean;
}

export interface AssetLimits {
    maxUploadBytes: number;
    maxUploadLabel: string;
    maxWidth: number;
    maxHeight: number;
    maxMegapixels: number;
    allowedMimeTypes: string[];
}

export interface AssetSummary {
    totalFiles: number;
    folderFiles: number;
    totalBytes: number;
    totalSizeLabel: string;
    folderBytes: number;
    folderSizeLabel: string;
    missingAltCount: number;
    missingRasterAltCount?: number;
    diskRootLabel: string;
}

export interface AssetsIndexPayload {
    assets: AssetItemDto[];
    folders: AssetFolderNode[];
    filters: AssetFilters;
    summary: AssetSummary;
    permissions: AssetPermissions;
    limits: AssetLimits;
}

export interface CropRectFraction {
    /** Left edge as `0..=1` fraction of the EXIF-oriented image width. */
    x: number;
    /** Top edge as `0..=1` fraction of the EXIF-oriented image height. */
    y: number;
    /** Width as `(0, 1]` fraction of the EXIF-oriented image width. */
    width: number;
    /** Height as `(0, 1]` fraction of the EXIF-oriented image height. */
    height: number;
}

export interface UploadQueueItem {
    id: string;
    file: File;
    filename: string;
    size: number;
    sizeLabel: string;
    folder: string;
    status: 'queued' | 'uploading' | 'done' | 'error';
    progress: number;
    loadedBytes: number;
    errorMessage?: string | null;
    uploadedAsset?: AssetItemDto | null;
}
