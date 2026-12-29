import {
    CSRF_ERROR_HEADER,
    CSRF_MISMATCH_VALUE,
    buildCsrfHeaders,
    buildJsonHeaders,
    cpFetch,
    isSameOriginRequest,
    notifyCsrfMismatchToast,
    refreshCsrfToken,
    resolveCpPrefixFromDom,
} from '@/lib/csrf';
import type { AudioTranscriptSegmentDto } from '@/types/ai';
import type { SharedUser } from '@/types/inertia';
import type {
    AssetBacklink,
    AssetItemDto,
    AssetsIndexPayload,
    CropRectFraction,
    FocalPointPercent,
} from '@/types/media';

/**
 * Evaluates whether a signed-in CP user holds any of `requiredPermissions`, mirroring the
 * backend's `User::permission_matches` wildcard rules (`*`, `assets.*`).
 */
export function userHasAnyPermission(
    user: SharedUser | null | undefined,
    requiredPermissions: readonly string[],
): boolean {
    if (!user) return false;
    if (user.isSuperAdmin) return true;
    const granted = user.permissions ?? [];
    for (const perm of granted) {
        if (perm === '*') return true;
        for (const req of requiredPermissions) {
            if (perm === req) return true;
            if (perm.endsWith('.*')) {
                const prefix = perm.slice(0, -1);
                if (req.startsWith(prefix)) return true;
            }
        }
    }
    return false;
}

export interface FetchAssetsParams {
    assetsUrl?: string;
    folder?: string;
    q?: string;
    mime?: string;
    sort?: string;
    recent?: boolean;
    recursive?: boolean;
    signal?: AbortSignal;
}

export async function fetchAssetsList({
    assetsUrl = `${resolveCpPrefixFromDom()}/assets`,
    folder = '',
    q = '',
    mime = 'all',
    sort = 'newest',
    recent = false,
    recursive,
    signal,
}: FetchAssetsParams = {}): Promise<AssetsIndexPayload> {
    const params = new URLSearchParams();
    if (folder.trim()) params.set('folder', folder.trim());
    if (q.trim()) params.set('q', q.trim());
    if (mime && mime !== 'all') params.set('mime', mime);
    if (sort && sort !== 'newest') params.set('sort', sort);
    if (recent) params.set('recent', 'true');
    if (typeof recursive === 'boolean') params.set('recursive', recursive ? 'true' : 'false');

    const qs = params.toString();
    const url = qs ? `${assetsUrl}?${qs}` : assetsUrl;

    const resp = await fetch(url, {
        credentials: 'same-origin',
        headers: {
            Accept: 'application/json',
            'X-Requested-With': 'XMLHttpRequest',
        },
        signal,
    });

    const data = (await resp.json().catch(() => ({}))) as Partial<AssetsIndexPayload> & {
        message?: string;
    };

    if (!resp.ok) {
        throw new Error(data.message || `Failed to load assets (${resp.status}).`);
    }

    return {
        assets: data.assets ?? [],
        folders: data.folders ?? [],
        filters: data.filters ?? {
            folder: folder.trim(),
            q: q.trim(),
            mime,
            sort,
            select: null,
        },
        summary: data.summary ?? {
            totalFiles: data.assets?.length ?? 0,
            folderFiles: data.assets?.length ?? 0,
            totalBytes: 0,
            totalSizeLabel: '0 B',
            folderBytes: 0,
            folderSizeLabel: '0 B',
            missingAltCount: 0,
            diskRootLabel: 'public/assets',
        },
        permissions: data.permissions ?? {
            canUpload: false,
            canEdit: false,
            canDelete: false,
            canCreateFolder: false,
        },
        limits: data.limits ?? {
            maxUploadBytes: 25 * 1024 * 1024,
            maxUploadLabel: '25 MB',
            maxWidth: 8192,
            maxHeight: 8192,
            maxMegapixels: 25,
            allowedMimeTypes: [],
        },
    };
}

export interface UploadAssetResponse {
    ok: boolean;
    url: string;
    path: string;
    alt?: string | null;
    thumbUrl?: string | null;
    asset: AssetItemDto;
    message?: string;
}

export interface UploadAssetOptions {
    file: File;
    folder?: string;
    alt?: string;
    replacePath?: string;
    uploadUrl?: string;
    onProgress?: (percent: number, loadedBytes: number) => void;
    /** Prefer `fetch` when `onProgress` is omitted (also keeps Vitest fetch mocks simple). */
    useFetch?: boolean;
}

export async function uploadAssetFile({
    file,
    folder,
    alt,
    replacePath,
    uploadUrl = `${resolveCpPrefixFromDom()}/assets/upload`,
    onProgress,
    useFetch = !onProgress,
}: UploadAssetOptions): Promise<UploadAssetResponse> {
    const formData = new FormData();
    formData.append('file', file);
    if (folder?.trim()) {
        formData.append('folder', folder.trim());
    }
    if (alt?.trim()) {
        formData.append('alt', alt.trim());
    }
    if (replacePath?.trim()) {
        formData.append('replace_path', replacePath.trim());
    }

    if (useFetch || typeof XMLHttpRequest === 'undefined') {
        const headers: Record<string, string> = {
            Accept: 'application/json',
            'X-Requested-With': 'XMLHttpRequest',
        };

        const resp = await cpFetch(uploadUrl, {
            method: 'POST',
            credentials: 'same-origin',
            headers,
            body: formData,
        });
        const body = (await resp.json().catch(() => ({}))) as Partial<UploadAssetResponse> & {
            message?: string;
        };
        if (!resp.ok || !body.asset) {
            throw new Error(body.message || `Upload failed (${resp.status}).`);
        }
        onProgress?.(100, file.size);
        return body as UploadAssetResponse;
    }

    const sameOrigin = isSameOriginRequest(uploadUrl);

    const sendViaXhr = (allowCsrfRetry: boolean): Promise<UploadAssetResponse> =>
        new Promise<UploadAssetResponse>((resolve, reject) => {
            const xhr = new XMLHttpRequest();
            xhr.open('POST', uploadUrl, true);
            xhr.setRequestHeader('Accept', 'application/json');
            xhr.setRequestHeader('X-Requested-With', 'XMLHttpRequest');
            if (sameOrigin) {
                xhr.withCredentials = true;
                for (const [headerName, headerValue] of Object.entries(buildCsrfHeaders())) {
                    xhr.setRequestHeader(headerName, headerValue);
                }
            }

            xhr.upload.onprogress = (ev) => {
                if (ev.lengthComputable && ev.total > 0) {
                    const pct = Math.min(99, Math.round((ev.loaded / ev.total) * 100));
                    onProgress?.(pct, ev.loaded);
                }
            };

            xhr.onerror = () => {
                reject(new Error(`Network error while uploading ${file.name}.`));
            };

            xhr.onabort = () => {
                reject(new Error(`Upload aborted for ${file.name}.`));
            };

            xhr.ontimeout = () => {
                reject(new Error(`Upload timed out for ${file.name}.`));
            };

            xhr.onload = () => {
                let parsed: (Partial<UploadAssetResponse> & { message?: string }) | null = null;
                try {
                    parsed = JSON.parse(xhr.responseText || '{}') as Partial<UploadAssetResponse> & {
                        message?: string;
                    };
                } catch {
                    parsed = null;
                }
                if (xhr.status >= 200 && xhr.status < 300 && parsed?.asset) {
                    onProgress?.(100, file.size);
                    resolve(parsed as UploadAssetResponse);
                    return;
                }

                const csrfErr = xhr.getResponseHeader(CSRF_ERROR_HEADER)?.trim().toLowerCase();
                if (sameOrigin && xhr.status === 403 && csrfErr === CSRF_MISMATCH_VALUE) {
                    if (allowCsrfRetry) {
                        void refreshCsrfToken().then((refreshed) => {
                            if (refreshed) {
                                sendViaXhr(false).then(resolve, reject);
                            } else {
                                notifyCsrfMismatchToast({ refreshed: false });
                                reject(
                                    new Error(
                                        parsed?.message ||
                                            'Session security token expired. Reload and try again.',
                                    ),
                                );
                            }
                        });
                        return;
                    }
                    notifyCsrfMismatchToast({ refreshed: false });
                } else if (sameOrigin && !allowCsrfRetry && xhr.status === 401) {
                    notifyCsrfMismatchToast({ refreshed: false });
                }

                reject(new Error(parsed?.message || `Upload failed (${xhr.status}).`));
            };

            xhr.send(formData);
        });

    return sendViaXhr(true);
}

export interface UpdateAssetMetaInput {
    path: string;
    alt?: string;
    caption?: string;
    credit?: string;
    focalPoint?: FocalPointPercent;
    transcript?: string;
    transcriptSegments?: AudioTranscriptSegmentDto[];
    metaUrl?: string;
}

export async function updateAssetMeta({
    path,
    alt,
    caption,
    credit,
    focalPoint,
    transcript,
    transcriptSegments,
    metaUrl = `${resolveCpPrefixFromDom()}/assets/meta`,
}: UpdateAssetMetaInput): Promise<{ asset: AssetItemDto; message: string }> {
    const payload: Record<string, unknown> = { path };
    if (alt !== undefined) payload.alt = alt;
    if (caption !== undefined) payload.caption = caption;
    if (credit !== undefined) payload.credit = credit;
    if (focalPoint !== undefined) payload.focalPoint = focalPoint;
    if (transcript !== undefined) payload.transcript = transcript;
    if (transcriptSegments !== undefined) payload.transcriptSegments = transcriptSegments;

    const resp = await cpFetch(metaUrl, {
        method: 'PUT',
        credentials: 'same-origin',
        headers: buildJsonHeaders(),
        body: JSON.stringify(payload),
    });
    const body = (await resp.json().catch(() => ({}))) as {
        ok?: boolean;
        asset?: AssetItemDto;
        message?: string;
    };
    if (!resp.ok || !body.asset) {
        throw new Error(body.message || `Failed to save asset metadata (${resp.status}).`);
    }
    return {
        asset: body.asset,
        message: body.message || 'Asset metadata saved.',
    };
}

export async function deleteAssetByPath({
    path,
    force = false,
    deleteUrl = `${resolveCpPrefixFromDom()}/assets`,
}: {
    path: string;
    force?: boolean;
    deleteUrl?: string;
}): Promise<
    | { ok: true; path: string; backlinkCount: number; message: string }
    | { ok: false; conflict: true; backlinks: AssetBacklink[]; backlinkCount: number; message: string }
> {
    const resp = await cpFetch(deleteUrl, {
        method: 'DELETE',
        credentials: 'same-origin',
        headers: buildJsonHeaders(),
        body: JSON.stringify({ path, force }),
    });
    const body = (await resp.json().catch(() => ({}))) as {
        ok?: boolean;
        path?: string;
        error?: string;
        message?: string;
        backlinks?: AssetBacklink[];
        backlinkCount?: number;
    };

    if (resp.status === 409 && body.error === 'asset_referenced') {
        return {
            ok: false,
            conflict: true,
            backlinks: body.backlinks ?? [],
            backlinkCount: body.backlinkCount ?? body.backlinks?.length ?? 0,
            message: body.message || 'Asset is referenced by existing content.',
        };
    }

    if (!resp.ok) {
        throw new Error(body.message || `Failed to delete asset (${resp.status}).`);
    }

    return {
        ok: true,
        path: body.path ?? path,
        backlinkCount: body.backlinkCount ?? 0,
        message: body.message || 'Asset deleted.',
    };
}

export async function createAssetFolder({
    name,
    parent,
    foldersUrl = `${resolveCpPrefixFromDom()}/assets/folders`,
}: {
    name: string;
    parent?: string;
    foldersUrl?: string;
}): Promise<{ path: string; name: string; message: string }> {
    const resp = await cpFetch(foldersUrl, {
        method: 'POST',
        credentials: 'same-origin',
        headers: buildJsonHeaders(),
        body: JSON.stringify({ name, parent: parent || undefined }),
    });
    const body = (await resp.json().catch(() => ({}))) as {
        ok?: boolean;
        path?: string;
        name?: string;
        folder?: { path?: string; name?: string };
        message?: string;
    };
    const resolvedPath = body.path ?? body.folder?.path;
    const resolvedName = body.name ?? body.folder?.name ?? name;
    if (!resp.ok || !resolvedPath) {
        throw new Error(body.message || `Failed to create folder (${resp.status}).`);
    }
    return {
        path: resolvedPath,
        name: resolvedName,
        message: body.message || `Created folder "${resolvedName}".`,
    };
}

export interface CropAssetInput {
    path: string;
    crop: CropRectFraction;
    outputWidth: number;
    outputHeight: number;
    filename: string;
    cropUrl?: string;
}

export interface CropAssetResponse {
    ok: boolean;
    url: string;
    path: string;
    alt?: string | null;
    thumbUrl?: string | null;
    previewUrl?: string | null;
    asset: AssetItemDto;
    renamed?: boolean;
}

export async function cropAssetFile({
    path,
    crop,
    outputWidth,
    outputHeight,
    filename,
    cropUrl = `${resolveCpPrefixFromDom()}/assets/crop`,
}: CropAssetInput): Promise<CropAssetResponse> {
    const resp = await cpFetch(cropUrl, {
        method: 'POST',
        credentials: 'same-origin',
        headers: buildJsonHeaders(),
        body: JSON.stringify({
            path,
            crop,
            outputWidth,
            outputHeight,
            filename,
        }),
    });
    const body = (await resp.json().catch(() => ({}))) as Partial<CropAssetResponse> & {
        message?: string;
    };
    if (!resp.ok || !body.asset) {
        throw new Error(body.message || `Failed to crop image (${resp.status}).`);
    }
    return body as CropAssetResponse;
}
