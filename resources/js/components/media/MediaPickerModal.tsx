import * as React from 'react';
import { createPortal } from 'react-dom';
import {
    AlertTriangle,
    Check,
    Clock,
    FileText,
    Folder,
    FolderOpen,
    Grid3X3,
    Image as ImageIcon,
    List,
    Loader2,
    Search,
    Upload,
    X,
} from 'lucide-react';
import { toast } from 'sonner';
import { StudioPortalProvider } from '@/components/studio/StudioPortalContext';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { fetchAssetsList, updateAssetMeta, uploadAssetFile } from '@/lib/assetApi';
import { resolveCpPrefixFromDom } from '@/lib/csrf';
import { focalToObjectPosition, formatFocalLabel } from '@/lib/focalPoint';
import { cn } from '@/lib/utils';
import type { AssetFolderNode, AssetItemDto } from '@/types/media';

export interface MediaPickerModalProps {
    open: boolean;
    onOpenChange: (open: boolean) => void;
    /** Single-asset or multi-asset selection mode. */
    mode?: 'single' | 'multiple';
    /** Optional max number of assets selectable in `multiple` mode. */
    maxSelection?: number;
    /** Optional MIME filter preset (`'all' | 'images' | 'documents'`). */
    acceptMime?: 'all' | 'images' | 'documents';
    /** Optional starting folder path (e.g. `images/2026`). */
    initialFolder?: string;
    /** Currently selected asset relative paths (pre-highlighted on open). */
    selectedPaths?: readonly string[];
    /** Modal heading (e.g. `Insert image` or `Choose asset`). */
    title?: string;
    /** Subtitle displayed beneath the modal title. */
    subtitle?: string;
    /** Primary confirm CTA label (e.g. `Insert image` or `Select asset`). */
    confirmLabel?: string;
    /** Endpoint overrides for testing or custom prefixes. */
    assetsUrl?: string;
    uploadUrl?: string;
    metaUrl?: string;
    /** Called with the chosen asset(s) (with any inline alt/caption edits already persisted). */
    onSelect: (assets: AssetItemDto[]) => void;
}

type LeftRailFilter =
    | { kind: 'all' }
    | { kind: 'recent' }
    | { kind: 'folder'; path: string };

function extensionLabel(asset: AssetItemDto): string {
    const dot = asset.filename.lastIndexOf('.');
    if (dot > 0 && dot < asset.filename.length - 1) {
        return asset.filename.slice(dot + 1).toUpperCase();
    }
    return asset.category.toUpperCase();
}

/**
 * Reusable Visual Media Picker Modal (`T4.10`, Paraframe `frame:7fnqylbs1z`, `z-[110]`):
 * - 960px studio dialog with dimmed no-blur backdrop (`R4.1 §5.2`), left folder rail,
 *   searchable grid/list browser with inline drag-drop & Upload button, and right-hand
 *   preview panel with live Alt text & Caption editing.
 * - Used identically by both `AssetField` and `AesopEditor` (`/` Image command).
 */
export function MediaPickerModal({
    open,
    onOpenChange,
    mode = 'single',
    maxSelection,
    acceptMime = 'all',
    initialFolder = '',
    selectedPaths = [],
    title = mode === 'multiple' ? 'Select assets' : 'Insert image',
    subtitle = 'Choose from your media library or upload a new file',
    confirmLabel,
    assetsUrl = `${resolveCpPrefixFromDom()}/assets`,
    uploadUrl = `${resolveCpPrefixFromDom()}/assets/upload`,
    metaUrl = `${resolveCpPrefixFromDom()}/assets/meta`,
    onSelect,
}: MediaPickerModalProps) {
    const [portalContainer, setPortalContainer] = React.useState<HTMLDivElement | null>(null);
    const fileInputRef = React.useRef<HTMLInputElement | null>(null);
    const searchInputRef = React.useRef<HTMLInputElement | null>(null);

    const [railFilter, setRailFilter] = React.useState<LeftRailFilter>(() =>
        initialFolder ? { kind: 'folder', path: initialFolder } : { kind: 'all' },
    );
    const [searchQuery, setSearchQuery] = React.useState('');
    const [debouncedQuery, setDebouncedQuery] = React.useState('');
    const [mimeFilter, setMimeFilter] = React.useState<string>(acceptMime);
    const [viewMode, setViewMode] = React.useState<'grid' | 'list'>('grid');
    const [loading, setLoading] = React.useState(false);
    const [loadError, setLoadError] = React.useState<string | null>(null);
    const [uploading, setUploading] = React.useState(false);
    const [dragOver, setDragOver] = React.useState(false);

    const [assets, setAssets] = React.useState<AssetItemDto[]>([]);
    const [folders, setFolders] = React.useState<AssetFolderNode[]>([]);
    const [totalFiles, setTotalFiles] = React.useState(0);
    const [canUpload, setCanUpload] = React.useState(true);
    const [canEditMeta, setCanEditMeta] = React.useState(true);

    // Selected asset map preserves selection order across folder switches.
    const [selectedMap, setSelectedMap] = React.useState<Record<string, AssetItemDto>>({});
    const [selectedOrder, setSelectedOrder] = React.useState<string[]>([]);
    const [focusedPath, setFocusedPath] = React.useState<string | null>(null);

    // Inline Alt text & Caption editing for the currently focused asset.
    const [draftAlt, setDraftAlt] = React.useState('');
    const [draftCaption, setDraftCaption] = React.useState('');
    const [committing, setCommitting] = React.useState(false);

    // Reset filter/selection state whenever the modal transitions to open.
    React.useEffect(() => {
        if (!open) return;
        setRailFilter(initialFolder ? { kind: 'folder', path: initialFolder } : { kind: 'all' });
        setMimeFilter(acceptMime);
        setSearchQuery('');
        setDebouncedQuery('');
        setSelectedOrder([...selectedPaths]);
        setSelectedMap({});
        setFocusedPath(selectedPaths[0] ?? null);
        requestAnimationFrame(() => {
            searchInputRef.current?.focus();
        });
    }, [open, acceptMime, initialFolder]); // eslint-disable-line react-hooks/exhaustive-deps

    // Debounce search query by 180ms.
    React.useEffect(() => {
        const timer = setTimeout(() => {
            setDebouncedQuery(searchQuery.trim());
        }, 180);
        return () => clearTimeout(timer);
    }, [searchQuery]);

    // Fetch assets whenever open or query/folder/mime changes.
    React.useEffect(() => {
        if (!open) return;
        const controller = new AbortController();
        setLoading(true);
        setLoadError(null);

        const activeFolder = railFilter.kind === 'folder' ? railFilter.path : '';
        const isRecent = railFilter.kind === 'recent';

        fetchAssetsList({
            assetsUrl,
            folder: activeFolder,
            q: debouncedQuery,
            mime: mimeFilter,
            sort: 'newest',
            recent: isRecent,
            signal: controller.signal,
        })
            .then((res) => {
                setAssets(res.assets);
                setFolders(res.folders);
                setTotalFiles(res.summary.totalFiles);
                setCanUpload(res.permissions.canUpload);
                setCanEditMeta(res.permissions.canEdit);

                // Hydrate any pre-selected paths found in the fetched list.
                setSelectedMap((prev) => {
                    const next = { ...prev };
                    for (const item of res.assets) {
                        if (selectedOrder.includes(item.path) || prev[item.path]) {
                            next[item.path] = item;
                        }
                    }
                    return next;
                });

                // Default focus to first pre-selected or first visible asset so preview rail is immediately populated.
                setFocusedPath((prev) => {
                    if (prev && res.assets.some((a) => a.path === prev)) return prev;
                    const pre = selectedOrder.find((p) => res.assets.some((a) => a.path === p));
                    return pre ?? res.assets[0]?.path ?? null;
                });
            })
            .catch((err: unknown) => {
                if (err instanceof DOMException && err.name === 'AbortError') return;
                setLoadError(err instanceof Error ? err.message : 'Unable to load assets.');
            })
            .finally(() => {
                setLoading(false);
            });

        return () => controller.abort();
    }, [open, assetsUrl, railFilter, debouncedQuery, mimeFilter]); // eslint-disable-line react-hooks/exhaustive-deps

    // Capture Escape while open so closing MediaPickerModal never propagates to a parent SlideoutDrawer.
    React.useEffect(() => {
        if (!open) return;
        const onKeyDown = (event: KeyboardEvent) => {
            if (event.key === 'Escape') {
                event.preventDefault();
                event.stopPropagation();
                onOpenChange(false);
            }
        };
        window.addEventListener('keydown', onKeyDown, true);
        return () => window.removeEventListener('keydown', onKeyDown, true);
    }, [open, onOpenChange]);

    const focusedAsset = React.useMemo<AssetItemDto | null>(() => {
        if (!focusedPath) return null;
        return assets.find((a) => a.path === focusedPath) ?? selectedMap[focusedPath] ?? null;
    }, [assets, focusedPath, selectedMap]);

    // Sync right-rail inline metadata inputs when focused asset switches.
    React.useEffect(() => {
        setDraftAlt(focusedAsset?.alt ?? '');
        setDraftCaption(focusedAsset?.caption ?? '');
    }, [focusedAsset?.path, focusedAsset?.alt, focusedAsset?.caption]);

    const selectedAssets = React.useMemo<AssetItemDto[]>(
        () =>
            selectedOrder
                .map((p) => selectedMap[p] ?? assets.find((a) => a.path === p))
                .filter((a): a is AssetItemDto => Boolean(a)),
        [assets, selectedMap, selectedOrder],
    );

    const toggleSelectAsset = React.useCallback(
        (asset: AssetItemDto) => {
            setFocusedPath(asset.path);
            if (mode === 'single') {
                setSelectedOrder([asset.path]);
                setSelectedMap({ [asset.path]: asset });
                return;
            }
            setSelectedOrder((prev) => {
                if (prev.includes(asset.path)) {
                    return prev.filter((p) => p !== asset.path);
                }
                if (maxSelection && prev.length >= maxSelection) {
                    toast.error(`You can select at most ${maxSelection} assets.`);
                    return prev;
                }
                return [...prev, asset.path];
            });
            setSelectedMap((prev) => ({
                ...prev,
                [asset.path]: asset,
            }));
        },
        [maxSelection, mode],
    );

    const handleUploadFiles = React.useCallback(
        async (files: File[]) => {
            if (files.length === 0 || uploading || !canUpload) return;
            const targetFolder = railFilter.kind === 'folder' ? railFilter.path : '';
            setUploading(true);
            try {
                const uploaded: AssetItemDto[] = [];
                for (const file of files) {
                    const res = await uploadAssetFile({
                        file,
                        folder: targetFolder,
                        uploadUrl,
                        useFetch: true,
                    });
                    uploaded.push(res.asset);
                }
                if (uploaded.length > 0) {
                    setAssets((prev) => {
                        const existingPaths = new Set(uploaded.map((u) => u.path));
                        return [...uploaded, ...prev.filter((a) => !existingPaths.has(a.path))];
                    });
                    setTotalFiles((prev) => prev + uploaded.length);
                    const last = uploaded[uploaded.length - 1];
                    setFocusedPath(last.path);
                    if (mode === 'single') {
                        setSelectedOrder([last.path]);
                        setSelectedMap({ [last.path]: last });
                    } else {
                        setSelectedOrder((prev) => {
                            const merged = [...prev];
                            for (const item of uploaded) {
                                if (!merged.includes(item.path)) {
                                    if (!maxSelection || merged.length < maxSelection) {
                                        merged.push(item.path);
                                    }
                                }
                            }
                            return merged;
                        });
                        setSelectedMap((prev) => {
                            const next = { ...prev };
                            for (const item of uploaded) {
                                next[item.path] = item;
                            }
                            return next;
                        });
                    }
                    toast.success(
                        uploaded.length === 1
                            ? `Uploaded "${uploaded[0].filename}".`
                            : `Uploaded ${uploaded.length} assets.`,
                    );
                }
            } catch (err) {
                toast.error(err instanceof Error ? err.message : 'Asset upload failed.');
            } finally {
                setUploading(false);
            }
        },
        [canUpload, maxSelection, mode, railFilter, uploadUrl, uploading],
    );

    const commitSelection = React.useCallback(
        async (overrideAssets?: AssetItemDto[]) => {
            const chosen = overrideAssets ?? selectedAssets;
            if (chosen.length === 0 || committing) return;

            setCommitting(true);
            try {
                let finalAssets = chosen;

                // Persist inline alt/caption edits for the focused asset before inserting.
                if (
                    focusedAsset &&
                    canEditMeta &&
                    chosen.some((a) => a.path === focusedAsset.path) &&
                    (draftAlt !== (focusedAsset.alt ?? '') ||
                        draftCaption !== (focusedAsset.caption ?? ''))
                ) {
                    try {
                        const saved = await updateAssetMeta({
                            path: focusedAsset.path,
                            alt: draftAlt,
                            caption: draftCaption,
                            credit: focusedAsset.credit ?? undefined,
                            focalPoint: focusedAsset.focalPoint,
                            metaUrl,
                        });
                        finalAssets = chosen.map((item) =>
                            item.path === saved.asset.path ? saved.asset : item,
                        );
                    } catch (err) {
                        toast.error(
                            err instanceof Error
                                ? err.message
                                : 'Could not save alt text before inserting.',
                        );
                    }
                }

                onSelect(finalAssets);
                onOpenChange(false);
            } finally {
                setCommitting(false);
            }
        },
        [
            canEditMeta,
            committing,
            draftAlt,
            draftCaption,
            focusedAsset,
            metaUrl,
            onOpenChange,
            onSelect,
            selectedAssets,
        ],
    );

    if (!open || typeof document === 'undefined') {
        return null;
    }

    const ctaLabel =
        confirmLabel ??
        (mode === 'multiple'
            ? selectedAssets.length > 0
                ? `Insert ${selectedAssets.length} ${selectedAssets.length === 1 ? 'asset' : 'assets'}`
                : 'Insert assets'
            : 'Insert image');

    const renderFolderTree = (nodes: AssetFolderNode[], depth = 0) =>
        nodes.map((node) => {
            const active = railFilter.kind === 'folder' && railFilter.path === node.path;
            return (
                <div key={node.path}>
                    <button
                        type="button"
                        onClick={() => setRailFilter({ kind: 'folder', path: node.path })}
                        style={{ paddingLeft: `${8 + depth * 12}px` }}
                        className={cn(
                            'flex w-full items-center gap-2 rounded-sm pr-2 py-1.5 text-left text-[12.5px] transition-colors cursor-pointer',
                            active
                                ? 'bg-accent-soft text-ink font-medium'
                                : 'text-ink-secondary hover:bg-subtle hover:text-ink',
                        )}
                    >
                        {active ? (
                            <FolderOpen
                                className="h-3.5 w-3.5 shrink-0 text-signal-strong"
                                strokeWidth={1.75}
                            />
                        ) : (
                            <Folder
                                className="h-3.5 w-3.5 shrink-0 text-ink-muted"
                                strokeWidth={1.75}
                            />
                        )}
                        <span className="truncate flex-1">{node.name}</span>
                        <span className="text-[11px] tabular-nums text-ink-muted">
                            {node.totalCount}
                        </span>
                    </button>
                    {node.children.length > 0 && renderFolderTree(node.children, depth + 1)}
                </div>
            );
        });

    return createPortal(
        <div
            role="dialog"
            aria-modal="true"
            aria-label={title}
            data-testid="media-picker-modal"
            className="fixed inset-0 z-[110] flex items-center justify-center p-4"
        >
            {/* Dimmed backdrop — strictly NO backdrop blur per Paraframe rules */}
            <div
                aria-hidden="true"
                onClick={() => onOpenChange(false)}
                className="fixed inset-0 bg-scrim-light"
            />

            <StudioPortalProvider container={portalContainer} floatingZIndex={115}>
                <div
                    ref={setPortalContainer}
                    className="relative z-[111] flex h-[min(640px,calc(100vh-40px))] w-[min(960px,calc(100vw-32px))] flex-col overflow-hidden rounded-xl border border-border bg-surface shadow-lg"
                >
                    {/* Header */}
                    <div className="flex h-14 shrink-0 items-center justify-between border-b border-border px-5">
                        <div className="min-w-0">
                            <h2 className="text-[15px] font-semibold text-ink leading-tight">
                                {title}
                            </h2>
                            <p className="text-[12px] text-ink-muted truncate">{subtitle}</p>
                        </div>
                        <button
                            type="button"
                            onClick={() => onOpenChange(false)}
                            aria-label="Close media picker"
                            className="inline-flex h-8 w-8 items-center justify-center rounded-sm text-ink-muted transition-colors hover:bg-subtle hover:text-ink cursor-pointer"
                        >
                            <X className="h-4 w-4" strokeWidth={1.75} />
                        </button>
                    </div>

                    {/* 3-Column Body */}
                    <div className="flex min-h-0 flex-1">
                        {/* Left Rail: All / Recent / Folders */}
                        <aside className="hidden w-[196px] shrink-0 flex-col gap-4 overflow-y-auto border-r border-border bg-canvas/60 p-3 sm:flex">
                            <div className="space-y-0.5">
                                <button
                                    type="button"
                                    onClick={() => setRailFilter({ kind: 'all' })}
                                    className={cn(
                                        'flex w-full items-center gap-2 rounded-sm px-2 py-1.5 text-left text-[12.5px] transition-colors cursor-pointer',
                                        railFilter.kind === 'all'
                                            ? 'bg-accent-soft text-ink font-medium'
                                            : 'text-ink-secondary hover:bg-subtle hover:text-ink',
                                    )}
                                >
                                    <ImageIcon
                                        className={cn(
                                            'h-3.5 w-3.5 shrink-0',
                                            railFilter.kind === 'all'
                                                ? 'text-signal-strong'
                                                : 'text-ink-muted',
                                        )}
                                        strokeWidth={1.75}
                                    />
                                    <span className="flex-1 truncate">All assets</span>
                                    <span className="text-[11px] tabular-nums text-ink-muted">
                                        {totalFiles}
                                    </span>
                                </button>
                                <button
                                    type="button"
                                    onClick={() => setRailFilter({ kind: 'recent' })}
                                    className={cn(
                                        'flex w-full items-center gap-2 rounded-sm px-2 py-1.5 text-left text-[12.5px] transition-colors cursor-pointer',
                                        railFilter.kind === 'recent'
                                            ? 'bg-accent-soft text-ink font-medium'
                                            : 'text-ink-secondary hover:bg-subtle hover:text-ink',
                                    )}
                                >
                                    <Clock
                                        className={cn(
                                            'h-3.5 w-3.5 shrink-0',
                                            railFilter.kind === 'recent'
                                                ? 'text-signal-strong'
                                                : 'text-ink-muted',
                                        )}
                                        strokeWidth={1.75}
                                    />
                                    <span className="flex-1 truncate">Recent</span>
                                </button>
                            </div>

                            {folders.length > 0 && (
                                <div className="space-y-1">
                                    <div className="px-2 text-[10.5px] font-semibold uppercase tracking-[0.06em] text-ink-muted">
                                        Folders
                                    </div>
                                    <div className="space-y-0.5">{renderFolderTree(folders)}</div>
                                </div>
                            )}
                        </aside>

                        {/* Center Browser: Toolbar + Grid/List */}
                        <div
                            className={cn(
                                'relative flex min-w-0 flex-1 flex-col',
                                dragOver && 'bg-accent-soft/20',
                            )}
                            onDragOver={(e) => {
                                if (!canUpload) return;
                                if (Array.from(e.dataTransfer.types).includes('Files')) {
                                    e.preventDefault();
                                    setDragOver(true);
                                }
                            }}
                            onDragLeave={(e) => {
                                if (e.currentTarget === e.target) setDragOver(false);
                            }}
                            onDrop={(e) => {
                                setDragOver(false);
                                if (!canUpload) return;
                                const files = Array.from(e.dataTransfer.files ?? []);
                                if (files.length === 0) return;
                                e.preventDefault();
                                void handleUploadFiles(files);
                            }}
                        >
                            {/* Toolbar */}
                            <div className="flex flex-wrap items-center gap-2 border-b border-border px-4 py-2.5">
                                <div className="relative flex-1 min-w-[160px]">
                                    <Search
                                        className="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-ink-muted"
                                        strokeWidth={1.75}
                                    />
                                    <Input
                                        ref={searchInputRef}
                                        value={searchQuery}
                                        onChange={(e) => setSearchQuery(e.target.value)}
                                        placeholder="Search assets…"
                                        aria-label="Search assets"
                                        className="h-8 pl-8 text-[12.5px]"
                                    />
                                </div>

                                <select
                                    aria-label="Filter asset type"
                                    value={mimeFilter}
                                    onChange={(e) => setMimeFilter(e.target.value)}
                                    className="h-8 rounded-sm border border-border bg-surface px-2.5 text-[12px] text-ink focus:border-border-focus focus:outline-none"
                                >
                                    <option value="all">All types</option>
                                    <option value="images">Images</option>
                                    <option value="documents">Documents</option>
                                    <option value="missing_alt">Missing alt</option>
                                </select>

                                <div className="inline-flex rounded-sm border border-border bg-subtle/60 p-0.5">
                                    <button
                                        type="button"
                                        onClick={() => setViewMode('grid')}
                                        aria-label="Grid view"
                                        aria-pressed={viewMode === 'grid'}
                                        className={cn(
                                            'inline-flex h-6 w-6 items-center justify-center rounded-xs cursor-pointer',
                                            viewMode === 'grid'
                                                ? 'bg-surface text-ink shadow-xs'
                                                : 'text-ink-muted hover:text-ink',
                                        )}
                                    >
                                        <Grid3X3 className="h-3.5 w-3.5" strokeWidth={1.75} />
                                    </button>
                                    <button
                                        type="button"
                                        onClick={() => setViewMode('list')}
                                        aria-label="List view"
                                        aria-pressed={viewMode === 'list'}
                                        className={cn(
                                            'inline-flex h-6 w-6 items-center justify-center rounded-xs cursor-pointer',
                                            viewMode === 'list'
                                                ? 'bg-surface text-ink shadow-xs'
                                                : 'text-ink-muted hover:text-ink',
                                        )}
                                    >
                                        <List className="h-3.5 w-3.5" strokeWidth={1.75} />
                                    </button>
                                </div>

                                {canUpload && (
                                    <>
                                        <input
                                            ref={fileInputRef}
                                            type="file"
                                            multiple={mode === 'multiple'}
                                            accept={
                                                acceptMime === 'images'
                                                    ? 'image/png,image/jpeg,image/webp,image/gif,image/avif,image/svg+xml'
                                                    : undefined
                                            }
                                            className="sr-only"
                                            onChange={(e) => {
                                                const files = Array.from(e.target.files ?? []);
                                                e.target.value = '';
                                                void handleUploadFiles(files);
                                            }}
                                        />
                                        <Button
                                            type="button"
                                            variant="outline"
                                            size="sm"
                                            disabled={uploading}
                                            onClick={() => fileInputRef.current?.click()}
                                            className="h-8 gap-1.5 text-[12px]"
                                        >
                                            {uploading ? (
                                                <Loader2 className="h-3.5 w-3.5 animate-spin" />
                                            ) : (
                                                <Upload className="h-3.5 w-3.5" strokeWidth={1.75} />
                                            )}
                                            <span>{uploading ? 'Uploading…' : 'Upload'}</span>
                                        </Button>
                                    </>
                                )}
                            </div>

                            {/* Asset Grid / List */}
                            <div className="flex-1 overflow-y-auto p-4">
                                {loading ? (
                                    <div className="flex h-full items-center justify-center gap-2 text-xs text-ink-muted">
                                        <Loader2 className="h-4 w-4 animate-spin text-signal-strong" />
                                        <span>Loading assets…</span>
                                    </div>
                                ) : loadError ? (
                                    <div className="flex h-full flex-col items-center justify-center gap-2 text-center">
                                        <p className="text-xs font-medium text-danger">{loadError}</p>
                                    </div>
                                ) : assets.length === 0 ? (
                                    <div className="flex h-full flex-col items-center justify-center gap-2 rounded-lg border border-dashed border-border p-8 text-center">
                                        <ImageIcon
                                            className="h-7 w-7 text-ink-muted/60"
                                            strokeWidth={1.5}
                                        />
                                        <p className="text-[13px] font-medium text-ink">
                                            No assets found
                                        </p>
                                        <p className="max-w-xs text-[12px] text-ink-muted">
                                            {debouncedQuery
                                                ? `No files matched "${debouncedQuery}".`
                                                : 'Drag and drop files here or click Upload to add your first asset.'}
                                        </p>
                                    </div>
                                ) : viewMode === 'grid' ? (
                                    <div className="grid grid-cols-2 gap-3 md:grid-cols-3">
                                        {assets.map((asset) => {
                                            const isSelected = selectedOrder.includes(asset.path);
                                            const thumbSrc = asset.thumbUrl ?? asset.url;
                                            return (
                                                <button
                                                    key={asset.path}
                                                    type="button"
                                                    data-asset-card={asset.path}
                                                    aria-pressed={isSelected}
                                                    onClick={() => toggleSelectAsset(asset)}
                                                    onDoubleClick={() => {
                                                        if (mode === 'single') {
                                                            void commitSelection([asset]);
                                                        }
                                                    }}
                                                    className={cn(
                                                        'group relative flex flex-col overflow-hidden rounded-md border bg-surface text-left transition-all cursor-pointer focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-border-focus',
                                                        isSelected
                                                            ? 'border-signal-strong ring-2 ring-signal-strong/25'
                                                            : 'border-border hover:border-border-strong',
                                                    )}
                                                >
                                                    <div className="relative aspect-[4/3] w-full overflow-hidden bg-subtle">
                                                        {asset.isImage ? (
                                                            <img
                                                                src={thumbSrc}
                                                                alt={asset.alt || asset.filename}
                                                                loading="lazy"
                                                                style={{
                                                                    objectPosition:
                                                                        focalToObjectPosition(
                                                                            asset.focalPoint,
                                                                        ),
                                                                }}
                                                                className={
                                                                    asset.isSvg
                                                                        ? 'h-full w-full object-contain p-3'
                                                                        : 'h-full w-full object-cover'
                                                                }
                                                            />
                                                        ) : (
                                                            <div className="flex h-full w-full flex-col items-center justify-center gap-1 text-ink-muted">
                                                                <FileText
                                                                    className="h-6 w-6"
                                                                    strokeWidth={1.5}
                                                                />
                                                                <span className="font-mono text-[10px] uppercase">
                                                                    {extensionLabel(asset)}
                                                                </span>
                                                            </div>
                                                        )}

                                                        {asset.missingAlt && (
                                                            <span className="absolute left-1.5 top-1.5 inline-flex items-center gap-1 rounded-xs border border-warning-border bg-surface/95 px-1.5 py-0.5 text-[10px] font-medium text-draft shadow-xs">
                                                                No alt
                                                            </span>
                                                        )}

                                                        {isSelected && (
                                                            <span className="absolute right-1.5 top-1.5 inline-flex h-5 w-5 items-center justify-center rounded-full bg-signal text-on-signal shadow-xs">
                                                                <Check
                                                                    className="h-3 w-3"
                                                                    strokeWidth={2.5}
                                                                />
                                                            </span>
                                                        )}
                                                    </div>

                                                    <div className="px-2.5 py-2">
                                                        <div className="truncate text-[12px] font-medium text-ink">
                                                            {asset.filename}
                                                        </div>
                                                        <div className="mt-0.5 truncate text-[11px] tabular-nums text-ink-muted">
                                                            {asset.dimensions
                                                                ? `${asset.dimensions} · ${asset.sizeLabel}`
                                                                : asset.sizeLabel}
                                                        </div>
                                                    </div>
                                                </button>
                                            );
                                        })}
                                    </div>
                                ) : (
                                    <div className="divide-y divide-border rounded-md border border-border">
                                        {assets.map((asset) => {
                                            const isSelected = selectedOrder.includes(asset.path);
                                            const thumbSrc = asset.thumbUrl ?? asset.url;
                                            return (
                                                <button
                                                    key={asset.path}
                                                    type="button"
                                                    data-asset-card={asset.path}
                                                    aria-pressed={isSelected}
                                                    onClick={() => toggleSelectAsset(asset)}
                                                    onDoubleClick={() => {
                                                        if (mode === 'single') {
                                                            void commitSelection([asset]);
                                                        }
                                                    }}
                                                    className={cn(
                                                        'flex w-full items-center gap-3 px-3 py-2 text-left transition-colors cursor-pointer',
                                                        isSelected
                                                            ? 'bg-row-selected shadow-[inset_3px_0_0_0_var(--signal)]'
                                                            : 'hover:bg-subtle/70',
                                                    )}
                                                >
                                                    <div className="h-9 w-11 shrink-0 overflow-hidden rounded-xs border border-border bg-subtle">
                                                        {asset.isImage ? (
                                                            <img
                                                                src={thumbSrc}
                                                                alt={asset.alt || asset.filename}
                                                                className="h-full w-full object-cover"
                                                            />
                                                        ) : (
                                                            <div className="grid h-full w-full place-items-center text-ink-muted">
                                                                <FileText className="h-4 w-4" />
                                                            </div>
                                                        )}
                                                    </div>
                                                    <div className="min-w-0 flex-1">
                                                        <div className="truncate text-[12.5px] font-medium text-ink">
                                                            {asset.filename}
                                                        </div>
                                                        <div className="truncate font-mono text-[11px] text-ink-muted">
                                                            {asset.path}
                                                        </div>
                                                    </div>
                                                    <div className="hidden text-right text-[11px] tabular-nums text-ink-muted sm:block">
                                                        <div>{asset.dimensions ?? '—'}</div>
                                                        <div>{asset.sizeLabel}</div>
                                                    </div>
                                                    {isSelected && (
                                                        <span className="inline-flex h-5 w-5 shrink-0 items-center justify-center rounded-full bg-signal text-on-signal">
                                                            <Check
                                                                className="h-3 w-3"
                                                                strokeWidth={2.5}
                                                            />
                                                        </span>
                                                    )}
                                                </button>
                                            );
                                        })}
                                    </div>
                                )}
                            </div>

                            {/* Drag-and-drop overlay */}
                            {dragOver && (
                                <div className="pointer-events-none absolute inset-3 z-10 flex flex-col items-center justify-center gap-2 rounded-lg border-2 border-dashed border-signal-strong bg-surface/90 text-center">
                                    <Upload className="h-6 w-6 text-signal-strong" strokeWidth={1.75} />
                                    <p className="text-[13px] font-semibold text-ink">
                                        Drop files to upload
                                    </p>
                                    <p className="text-[12px] text-ink-muted">
                                        {railFilter.kind === 'folder'
                                            ? `Uploading to ${railFilter.path}`
                                            : 'Uploading to root library'}
                                    </p>
                                </div>
                            )}
                        </div>

                        {/* Right Rail: Live Preview & Inline Alt/Caption */}
                        <aside className="hidden w-[264px] shrink-0 flex-col gap-3.5 overflow-y-auto border-l border-border bg-surface p-4 md:flex">
                            <div className="text-[10.5px] font-semibold uppercase tracking-[0.06em] text-ink-muted">
                                Preview
                            </div>
                            {focusedAsset ? (
                                <>
                                    <div className="overflow-hidden rounded-md border border-border bg-subtle aspect-[16/10]">
                                        {focusedAsset.isImage ? (
                                            <img
                                                src={
                                                    focusedAsset.previewUrl ??
                                                    focusedAsset.thumbUrl ??
                                                    focusedAsset.url
                                                }
                                                alt={focusedAsset.alt || focusedAsset.filename}
                                                style={{
                                                    objectPosition: focalToObjectPosition(
                                                        focusedAsset.focalPoint,
                                                    ),
                                                }}
                                                className={
                                                    focusedAsset.isSvg
                                                        ? 'h-full w-full object-contain p-4'
                                                        : 'h-full w-full object-cover'
                                                }
                                            />
                                        ) : (
                                            <div className="flex h-full w-full flex-col items-center justify-center gap-1.5 text-ink-muted">
                                                <FileText className="h-8 w-8" strokeWidth={1.5} />
                                                <span className="font-mono text-[11px] uppercase">
                                                    {extensionLabel(focusedAsset)}
                                                </span>
                                            </div>
                                        )}
                                    </div>

                                    <div className="space-y-1">
                                        <div className="break-all text-[13px] font-semibold text-ink">
                                            {focusedAsset.filename}
                                        </div>
                                        <div className="font-mono text-[11px] text-ink-muted">
                                            {[
                                                focusedAsset.dimensions,
                                                focusedAsset.sizeLabel,
                                                extensionLabel(focusedAsset),
                                            ]
                                                .filter(Boolean)
                                                .join(' · ')}
                                        </div>
                                    </div>

                                    <div className="space-y-1.5">
                                        <Label
                                            htmlFor="picker-alt-input"
                                            className="text-[12px] font-medium text-ink"
                                        >
                                            Alt text
                                        </Label>
                                        <Input
                                            id="picker-alt-input"
                                            value={draftAlt}
                                            onChange={(e) => setDraftAlt(e.target.value)}
                                            disabled={!canEditMeta}
                                            placeholder="Describe this image for screen readers…"
                                            className="h-8 text-[12.5px]"
                                        />
                                        {focusedAsset.isImage && !draftAlt.trim() && (
                                            <p className="flex items-center gap-1 text-[11px] text-draft">
                                                <AlertTriangle className="h-3 w-3 shrink-0" />
                                                <span>Missing alt text</span>
                                            </p>
                                        )}
                                    </div>

                                    <div className="space-y-1.5">
                                        <Label
                                            htmlFor="picker-caption-input"
                                            className="text-[12px] font-medium text-ink"
                                        >
                                            Caption
                                        </Label>
                                        <Input
                                            id="picker-caption-input"
                                            value={draftCaption}
                                            onChange={(e) => setDraftCaption(e.target.value)}
                                            disabled={!canEditMeta}
                                            placeholder="Optional figure caption…"
                                            className="h-8 text-[12.5px]"
                                        />
                                    </div>

                                    <div className="mt-auto rounded-md border border-border bg-subtle/50 px-2.5 py-2 text-[11px] text-ink-muted">
                                        <div className="flex items-center justify-between">
                                            <span>Focal point</span>
                                            <span className="font-mono tabular-nums text-ink">
                                                {formatFocalLabel(focusedAsset.focalPoint)}
                                            </span>
                                        </div>
                                    </div>
                                </>
                            ) : (
                                <div className="flex flex-1 flex-col items-center justify-center text-center text-[12px] text-ink-muted">
                                    Select an asset to inspect details and alt text.
                                </div>
                            )}
                        </aside>
                    </div>

                    {/* Footer */}
                    <div className="flex h-14 shrink-0 items-center justify-between border-t border-border bg-surface px-5">
                        <div className="min-w-0 truncate text-[12px] text-ink-secondary">
                            {selectedAssets.length === 0 ? (
                                <span className="text-ink-muted">No asset selected</span>
                            ) : selectedAssets.length === 1 ? (
                                <span>
                                    <span className="font-medium text-ink">1 selected</span>
                                    {' · '}
                                    <span>{selectedAssets[0].filename}</span>
                                    {selectedAssets[0].dimensions
                                        ? ` (${selectedAssets[0].dimensions})`
                                        : ''}
                                </span>
                            ) : (
                                <span>
                                    <span className="font-medium text-ink">
                                        {selectedAssets.length} selected
                                    </span>
                                    {maxSelection ? ` of ${maxSelection} max` : ''}
                                </span>
                            )}
                        </div>
                        <div className="flex items-center gap-2">
                            <Button
                                type="button"
                                variant="outline"
                                size="sm"
                                onClick={() => onOpenChange(false)}
                            >
                                Cancel
                            </Button>
                            <Button
                                type="button"
                                size="sm"
                                disabled={selectedAssets.length === 0 || committing}
                                onClick={() => void commitSelection()}
                            >
                                {committing ? 'Inserting…' : ctaLabel}
                            </Button>
                        </div>
                    </div>
                </div>
            </StudioPortalProvider>
        </div>,
        document.body,
    );
}
