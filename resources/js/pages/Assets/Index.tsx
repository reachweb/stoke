import * as React from 'react';
import { Head, Link, router, usePage } from '@inertiajs/react';
import {
    AlertCircle,
    AlertTriangle,
    ArrowUpRight,
    Check,
    CheckCircle2,
    ChevronRight,
    Copy,
    Crosshair,
    Download,
    FileAudio,
    FileText,
    Film,
    Folder,
    FolderOpen,
    FolderPlus,
    Grid3X3,
    Image as ImageIcon,
    Link2,
    List,
    Loader2,
    RefreshCw,
    Search,
    Trash2,
    Upload,
    X,
} from 'lucide-react';
import { AiIcon } from '@/components/icons/AiIcon';
import { toast } from 'sonner';
import { AudioTranscriptInspector } from '@/components/media/AudioTranscriptInspector';
import { FocalPointEditor } from '@/components/media/FocalPointEditor';
import { GenerateAltTextDialog } from '@/components/media/GenerateAltTextDialog';
import { GenerateImageSlideout } from '@/components/media/GenerateImageSlideout';
import { StudioLayout } from '@/layouts/StudioLayout';
import { SlideoutStackHost } from '@/components/studio/SlideoutDrawer';
import {
    SlideoutStackProvider,
    useSlideoutStack,
} from '@/components/studio/SlideoutStackContext';
import { StatusChip } from '@/components/studio/StatusChip';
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
import {
    Dialog,
    DialogContent,
    DialogDescription,
    DialogFooter,
    DialogHeader,
    DialogTitle,
} from '@/components/ui/dialog';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { NativeSelect } from '@/components/ui/NativeSelect';
import { copyTextToClipboard } from '@/lib/clipboard';
import {
    createAssetFolder,
    deleteAssetByPath,
    updateAssetMeta,
    uploadAssetFile,
} from '@/lib/assetApi';
import { buildJsonHeaders, cpFetch } from '@/lib/csrf';
import {
    focalToObjectPosition,
    formatAssetBytes,
    formatFocalLabel,
} from '@/lib/focalPoint';
import { cn } from '@/lib/utils';
import type { SharedPageProps, SharedSite } from '@/types/inertia';
import type {
    AssetBacklink,
    AssetFolderNode,
    AssetItemDto,
    AssetsIndexPayload,
    UploadQueueItem,
} from '@/types/media';

type AssetsPageProps = SharedPageProps & AssetsIndexPayload;

function buildBreadcrumbs(folder: string): Array<{ label: string; path: string }> {
    const items: Array<{ label: string; path: string }> = [{ label: 'All assets', path: '' }];
    if (!folder) return items;
    const segments = folder.split('/').filter(Boolean);
    let acc = '';
    for (const seg of segments) {
        acc = acc ? `${acc}/${seg}` : seg;
        items.push({ label: seg, path: acc });
    }
    return items;
}

function extensionForAsset(asset: AssetItemDto): string {
    const dot = asset.filename.lastIndexOf('.');
    if (dot > 0 && dot < asset.filename.length - 1) {
        return asset.filename.slice(dot + 1).toUpperCase();
    }
    return asset.category.toUpperCase();
}

function truncateMiddleFilename(filename: string, maxLen = 22): string {
    if (filename.length <= maxLen) return filename;
    const dot = filename.lastIndexOf('.');
    const ext = dot > 0 && filename.length - dot <= 8 ? filename.slice(dot) : '';
    const keepEnd = Math.max(ext.length + 3, 7);
    const keepStart = Math.max(5, maxLen - keepEnd - 1);
    return `${filename.slice(0, keepStart)}…${filename.slice(filename.length - keepEnd)}`;
}

const EMPTY_SITES: SharedSite[] = [];
const AUDIO_TILE_WAVEFORM_HEIGHTS = [
    18, 36, 26, 54, 72, 42, 66, 86, 52, 34, 62, 78, 48, 30, 56, 40, 24, 38, 22,
];

function AssetsIndexContent() {
    const props = usePage<AssetsPageProps>().props;
    const cpPrefix = (props.brand?.cpPrefix || '/cp').replace(/\/$/, '');
    const assetsUrl = `${cpPrefix}/assets`;
    const uploadUrl = `${cpPrefix}/assets/upload`;
    const metaUrl = `${cpPrefix}/assets/meta`;
    const foldersUrl = `${cpPrefix}/assets/folders`;

    const { openCustomSlideout, forcePopLayer } = useSlideoutStack();

    const [assets, setAssets] = React.useState<AssetItemDto[]>(props.assets ?? []);
    const [folders, setFolders] = React.useState<AssetFolderNode[]>(props.folders ?? []);
    const [summary, setSummary] = React.useState(props.summary);
    const [selectedPath, setSelectedPath] = React.useState<string | null>(
        props.filters.select ?? props.assets[0]?.path ?? null,
    );
    const [viewMode, setViewMode] = React.useState<'grid' | 'list'>('grid');
    const [searchInput, setSearchInput] = React.useState(props.filters.q ?? '');
    const searchInputRef = React.useRef(searchInput);
    searchInputRef.current = searchInput;
    const searchTimerRef = React.useRef<ReturnType<typeof setTimeout> | null>(null);
    const lastAppliedSearchRef = React.useRef((props.filters.q ?? '').trim());

    const cancelPendingSearch = React.useCallback(() => {
        if (searchTimerRef.current !== null) {
            clearTimeout(searchTimerRef.current);
            searchTimerRef.current = null;
        }
    }, []);

    React.useEffect(() => cancelPendingSearch, [cancelPendingSearch]);

    // Drag-and-drop + Upload queue state (`frame:0etazl1bjs`)
    const [dragOverStage, setDragOverStage] = React.useState(false);
    const [uploadQueue, setUploadQueue] = React.useState<UploadQueueItem[]>([]);
    const [queueMinimized, setQueueMinimized] = React.useState(false);
    const dragDepthRef = React.useRef(0);
    const fileInputRef = React.useRef<HTMLInputElement | null>(null);
    const replaceInputRef = React.useRef<HTMLInputElement | null>(null);

    // Quick inline inspector metadata editing
    const [inspectorAlt, setInspectorAlt] = React.useState('');
    const [inspectorCaption, setInspectorCaption] = React.useState('');
    const [inspectorCredit, setInspectorCredit] = React.useState('');
    const [savingMeta, setSavingMeta] = React.useState(false);
    const [generatingInlineAlt, setGeneratingInlineAlt] = React.useState(false);
    const activeAssetPathRef = React.useRef<string | null>(null);
    const inlineAltAbortRef = React.useRef<AbortController | null>(null);
    const mountedRef = React.useRef(true);

    React.useEffect(() => {
        mountedRef.current = true;
        return () => {
            mountedRef.current = false;
            inlineAltAbortRef.current?.abort();
        };
    }, []);

    // Bulk alt-text dialog (`frame:dcogwqss4l`)
    const [altTextDialogOpen, setAltTextDialogOpen] = React.useState(false);

    // AI feature flags from sanitized `props.ai`
    const aiEnabled = Boolean(props.ai?.enabled);
    const aiAltTextReady = aiEnabled && Boolean(props.ai?.capabilities?.altText);
    const aiImagesReady = aiEnabled && Boolean(props.ai?.capabilities?.images);
    const aiTranscriptionReady = aiEnabled && Boolean(props.ai?.capabilities?.transcription);

    // New folder dialog (`480px`, no blur)
    const [folderDialogOpen, setFolderDialogOpen] = React.useState(false);
    const [newFolderName, setNewFolderName] = React.useState('');
    const [creatingFolder, setCreatingFolder] = React.useState(false);
    const [folderError, setFolderError] = React.useState<string | null>(null);

    // Delete confirm dialog (`480px`, no blur, backlink-aware)
    const [deleteTarget, setDeleteTarget] = React.useState<AssetItemDto | null>(null);
    const [deleteBacklinks, setDeleteBacklinks] = React.useState<AssetBacklink[]>([]);
    const [deleting, setDeleting] = React.useState(false);

    // Sync local state whenever Inertia updates props.
    React.useEffect(() => {
        setAssets(props.assets ?? []);
        setFolders(props.folders ?? []);
        setSummary(props.summary);
        setSelectedPath((prev) => {
            if (props.filters.select && props.assets.some((a) => a.path === props.filters.select)) {
                return props.filters.select;
            }
            if (prev && props.assets.some((a) => a.path === prev)) {
                return prev;
            }
            return props.assets[0]?.path ?? null;
        });
    }, [props.assets, props.folders, props.summary, props.filters.select]);

    React.useEffect(() => {
        cancelPendingSearch();
        const nextQ = props.filters.q ?? '';
        setSearchInput(nextQ);
        searchInputRef.current = nextQ;
        lastAppliedSearchRef.current = nextQ.trim();
    }, [cancelPendingSearch, props.filters.q]);

    const selectedAsset = React.useMemo(
        () => assets.find((a) => a.path === selectedPath) ?? null,
        [assets, selectedPath],
    );

    React.useEffect(() => {
        const nextPath = selectedAsset?.path ?? null;
        if (activeAssetPathRef.current !== nextPath) {
            activeAssetPathRef.current = nextPath;
            inlineAltAbortRef.current?.abort();
            inlineAltAbortRef.current = null;
            setGeneratingInlineAlt(false);
        }
        setInspectorAlt(selectedAsset?.alt ?? '');
        setInspectorCaption(selectedAsset?.caption ?? '');
        setInspectorCredit(selectedAsset?.credit ?? '');
    }, [selectedAsset?.path, selectedAsset?.alt, selectedAsset?.caption, selectedAsset?.credit]);

    const inspectorDirty = React.useMemo(() => {
        if (!selectedAsset) return false;
        return (
            inspectorAlt !== (selectedAsset.alt ?? '') ||
            inspectorCaption !== (selectedAsset.caption ?? '') ||
            inspectorCredit !== (selectedAsset.credit ?? '')
        );
    }, [inspectorAlt, inspectorCaption, inspectorCredit, selectedAsset]);

    // Navigate with query params via Inertia partial reload.
    const navigateFilters = React.useCallback(
        (patch: Partial<{ folder: string; q: string; mime: string; sort: string }>) => {
            cancelPendingSearch();
            const next = {
                folder: patch.folder !== undefined ? patch.folder : props.filters.folder,
                q: patch.q !== undefined ? patch.q : searchInputRef.current.trim(),
                mime: patch.mime !== undefined ? patch.mime : props.filters.mime,
                sort: patch.sort !== undefined ? patch.sort : props.filters.sort,
            };
            lastAppliedSearchRef.current = next.q.trim();
            const params: Record<string, string> = {};
            if (next.folder) params.folder = next.folder;
            if (next.q) params.q = next.q;
            if (next.mime && next.mime !== 'all') params.mime = next.mime;
            if (next.sort && next.sort !== 'newest') params.sort = next.sort;

            router.get(assetsUrl, params, {
                preserveState: true,
                preserveScroll: true,
                replace: true,
            });
        },
        [
            assetsUrl,
            cancelPendingSearch,
            props.filters.folder,
            props.filters.mime,
            props.filters.sort,
        ],
    );

    const navigateFiltersRef = React.useRef(navigateFilters);
    navigateFiltersRef.current = navigateFilters;

    const handleSearchInputChange = React.useCallback(
        (value: string) => {
            setSearchInput(value);
            searchInputRef.current = value;
            cancelPendingSearch();
            const trimmed = value.trim();
            if (trimmed === lastAppliedSearchRef.current) return;
            searchTimerRef.current = setTimeout(() => {
                searchTimerRef.current = null;
                navigateFiltersRef.current({ q: trimmed });
            }, 220);
        },
        [cancelPendingSearch],
    );

    const updateAssetInList = React.useCallback((updated: AssetItemDto) => {
        setAssets((prev) => {
            const exists = prev.some((a) => a.path === updated.path);
            if (exists) {
                return prev.map((a) => (a.path === updated.path ? updated : a));
            }
            return [updated, ...prev];
        });
    }, []);

    const removeAssetFromList = React.useCallback((deletedPath: string) => {
        setAssets((prev) => {
            const next = prev.filter((a) => a.path !== deletedPath);
            setSelectedPath((current) => (current === deletedPath ? (next[0]?.path ?? null) : current));
            return next;
        });
    }, []);

    // Upload files with live progress queue (`frame:0etazl1bjs`).
    const enqueueUploads = React.useCallback(
        async (files: File[], replacePath?: string) => {
            if (!props.permissions.canUpload || files.length === 0) return;

            const activeFolder = props.filters.folder ?? '';
            const items: UploadQueueItem[] = files.map((file, idx) => ({
                id: `${Date.now()}-${idx}-${file.name}`,
                file,
                filename: file.name,
                size: file.size,
                sizeLabel: formatAssetBytes(file.size),
                folder: activeFolder,
                status: 'queued',
                progress: 0,
                loadedBytes: 0,
                errorMessage: null,
                uploadedAsset: null,
            }));

            setQueueMinimized(false);
            setUploadQueue((prev) => [...items, ...prev]);

            let uploadedCount = 0;
            let lastUploaded: AssetItemDto | null = null;

            for (const item of items) {
                setUploadQueue((prev) =>
                    prev.map((q) => (q.id === item.id ? { ...q, status: 'uploading', progress: 5 } : q)),
                );
                try {
                    const res = await uploadAssetFile({
                        file: item.file,
                        folder: replacePath ? undefined : activeFolder,
                        replacePath,
                        uploadUrl,
                        onProgress: (percent, loadedBytes) => {
                            setUploadQueue((prev) =>
                                prev.map((q) =>
                                    q.id === item.id ? { ...q, progress: percent, loadedBytes } : q,
                                ),
                            );
                        },
                    });
                    uploadedCount += 1;
                    lastUploaded = res.asset;
                    updateAssetInList(res.asset);
                    setUploadQueue((prev) =>
                        prev.map((q) =>
                            q.id === item.id
                                ? {
                                      ...q,
                                      status: 'done',
                                      progress: 100,
                                      loadedBytes: item.size,
                                      uploadedAsset: res.asset,
                                  }
                                : q,
                        ),
                    );
                } catch (err) {
                    const message = err instanceof Error ? err.message : 'Upload failed.';
                    setUploadQueue((prev) =>
                        prev.map((q) =>
                            q.id === item.id
                                ? { ...q, status: 'error', errorMessage: message }
                                : q,
                        ),
                    );
                    toast.error(`${item.filename}: ${message}`);
                }
            }

            if (uploadedCount > 0) {
                if (lastUploaded) {
                    setSelectedPath(lastUploaded.path);
                }
                toast.success(
                    replacePath
                        ? `Replaced "${lastUploaded?.filename ?? 'asset'}".`
                        : uploadedCount === 1
                          ? `Uploaded "${lastUploaded?.filename ?? 'asset'}".`
                          : `Uploaded ${uploadedCount} assets.`,
                );
                router.reload({ only: ['assets', 'folders', 'summary'] });
            }
        },
        [props.filters.folder, props.permissions.canUpload, updateAssetInList, uploadUrl],
    );

    const handleSaveInspectorMeta = async (e?: React.FormEvent) => {
        e?.preventDefault();
        if (!selectedAsset || !props.permissions.canEdit || savingMeta) return;
        setSavingMeta(true);
        try {
            const res = await updateAssetMeta({
                path: selectedAsset.path,
                alt: inspectorAlt,
                caption: inspectorCaption,
                credit: inspectorCredit,
                focalPoint: selectedAsset.focalPoint,
                metaUrl,
            });
            updateAssetInList(res.asset);
            toast.success(res.message);
            router.reload({ only: ['assets', 'summary'] });
        } catch (err) {
            toast.error(err instanceof Error ? err.message : 'Could not save metadata.');
        } finally {
            setSavingMeta(false);
        }
    };

    const handleGenerateInlineAlt = async () => {
        if (!selectedAsset || !selectedAsset.isRaster || !aiAltTextReady || generatingInlineAlt) {
            return;
        }
        const requestPath = selectedAsset.path;
        inlineAltAbortRef.current?.abort();
        const controller = new AbortController();
        inlineAltAbortRef.current = controller;
        setGeneratingInlineAlt(true);
        try {
            const resp = await cpFetch(
                `${cpPrefix}/api/ai/assets/alt-text`,
                {
                    method: 'POST',
                    credentials: 'same-origin',
                    headers: buildJsonHeaders(),
                    signal: controller.signal,
                    body: JSON.stringify({
                        path: requestPath,
                        apply: false,
                    }),
                },
                { cpPrefix },
            );
            if (!mountedRef.current || activeAssetPathRef.current !== requestPath) return;

            const body = (await resp.json().catch(() => ({}))) as {
                ok?: boolean;
                alt?: string;
                caption?: string | null;
                message?: string;
            };
            if (!resp.ok || !body.ok || !body.alt) {
                toast.error(body.message || `Could not generate alt text (${resp.status}).`);
                return;
            }
            setInspectorAlt(body.alt);
            if (body.caption) {
                const nextCaption = body.caption;
                setInspectorCaption((prev) => (prev.trim() ? prev : nextCaption));
            }
            toast.success('Drafted alt text. Save metadata to apply.');
        } catch (err) {
            if (err instanceof DOMException && err.name === 'AbortError') return;
            if (mountedRef.current && activeAssetPathRef.current === requestPath) {
                toast.error('Network error while generating alt text.');
            }
        } finally {
            if (inlineAltAbortRef.current === controller) {
                inlineAltAbortRef.current = null;
                if (mountedRef.current && activeAssetPathRef.current === requestPath) {
                    setGeneratingInlineAlt(false);
                }
            }
        }
    };

    const openGenerateImageSlideout = React.useCallback(() => {
        if (!aiImagesReady || !props.permissions.canUpload) return;
        openCustomSlideout({
            id: 'generate-image-slideout',
            title: 'Generate image',
            widthClass: 'max-w-[480px]',
            hideDefaultHeader: true,
            renderContent: ({ layerId, setDirty, registerSaveHandler, close }) => (
                <GenerateImageSlideout
                    cpPrefix={cpPrefix}
                    defaultFolder={props.filters.folder || 'generated'}
                    folders={folders}
                    canEditMeta={props.permissions.canEdit}
                    canDelete={props.permissions.canDelete}
                    onDirtyChange={setDirty}
                    onRegisterSaveHandler={registerSaveHandler}
                    onGeneratedSaved={(generatedPath) => {
                        setSelectedPath(generatedPath);
                        const slashIdx = generatedPath.lastIndexOf('/');
                        const targetFolder = slashIdx > 0 ? generatedPath.slice(0, slashIdx) : '';
                        const params: Record<string, string> = { select: generatedPath };
                        if (targetFolder) params.folder = targetFolder;
                        router.get(assetsUrl, params, {
                            preserveState: true,
                            replace: true,
                            only: ['assets', 'folders', 'summary', 'filters'],
                        });
                    }}
                    onClose={close}
                    onForceClose={() => forcePopLayer(layerId)}
                />
            ),
        });
    }, [
        aiImagesReady,
        assetsUrl,
        cpPrefix,
        folders,
        forcePopLayer,
        openCustomSlideout,
        props.filters.folder,
        props.permissions.canDelete,
        props.permissions.canEdit,
        props.permissions.canUpload,
    ]);

    const openFocalSlideout = React.useCallback(
        (asset: AssetItemDto) => {
            openCustomSlideout({
                title: asset.filename,
                subtitle: asset.path,
                parentTitle: 'Assets',
                renderContent: ({ layerId, depth, setDirty, registerSaveHandler, close }) => (
                    <FocalPointEditor
                        asset={asset}
                        layerId={layerId}
                        depth={depth}
                        canEdit={props.permissions.canEdit}
                        canDelete={props.permissions.canDelete}
                        metaEndpoint={metaUrl}
                        deleteEndpoint={assetsUrl}
                        onDirtyChange={setDirty}
                        onRegisterSaveHandler={registerSaveHandler}
                        onSaved={(updated) => {
                            updateAssetInList(updated);
                            router.reload({ only: ['assets', 'summary'] });
                        }}
                        onDeleted={(deletedPath) => {
                            removeAssetFromList(deletedPath);
                            close();
                            router.reload({ only: ['assets', 'folders', 'summary'] });
                        }}
                        onCancel={close}
                    />
                ),
            });
        },
        [
            assetsUrl,
            metaUrl,
            openCustomSlideout,
            props.permissions.canDelete,
            props.permissions.canEdit,
            removeAssetFromList,
            updateAssetInList,
        ],
    );

    const handleCreateFolder = async (e: React.FormEvent) => {
        e.preventDefault();
        const trimmed = newFolderName.trim();
        if (!trimmed) {
            setFolderError('Enter a folder name.');
            return;
        }
        setCreatingFolder(true);
        setFolderError(null);
        try {
            const res = await createAssetFolder({
                name: trimmed,
                parent: props.filters.folder || undefined,
                foldersUrl,
            });
            toast.success(res.message);
            setFolderDialogOpen(false);
            setNewFolderName('');
            navigateFilters({ folder: res.path });
        } catch (err) {
            setFolderError(err instanceof Error ? err.message : 'Could not create folder.');
        } finally {
            setCreatingFolder(false);
        }
    };

    const handleConfirmDelete = async () => {
        if (!deleteTarget || deleting) return;
        setDeleting(true);
        try {
            const res = await deleteAssetByPath({
                path: deleteTarget.path,
                force: true,
                deleteUrl: assetsUrl,
            });
            if (res.ok) {
                removeAssetFromList(deleteTarget.path);
                toast.success(res.message);
                setDeleteTarget(null);
                setDeleteBacklinks([]);
                router.reload({ only: ['assets', 'folders', 'summary'] });
            } else if (res.conflict) {
                setDeleteBacklinks(res.backlinks);
            }
        } catch (err) {
            toast.error(err instanceof Error ? err.message : 'Failed to delete asset.');
        } finally {
            setDeleting(false);
        }
    };

    const handleCopyPath = async (path: string) => {
        const copied = await copyTextToClipboard(path);
        if (copied) {
            toast.success('Copied asset path.');
        } else {
            toast.error('Unable to copy path to clipboard.');
        }
    };

    const breadcrumbs = React.useMemo(
        () => buildBreadcrumbs(props.filters.folder ?? ''),
        [props.filters.folder],
    );

    const svgAllowed = props.limits.allowedMimeTypes.includes('image/svg+xml');
    const missingRasterAltCount = summary.missingRasterAltCount ?? summary.missingAltCount;
    const isRecursive =
        props.filters.recursive ?? (!props.filters.folder || Boolean(props.filters.q));
    const activeUploadsCount = uploadQueue.filter(
        (i) => i.status === 'queued' || i.status === 'uploading',
    ).length;

    const renderFolderTree = (nodes: AssetFolderNode[], depth = 0) =>
        nodes.map((node) => {
            const active = props.filters.folder === node.path;
            return (
                <div key={node.path}>
                    <button
                        type="button"
                        onClick={() => navigateFilters({ folder: node.path })}
                        style={{ paddingLeft: `${10 + depth * 12}px` }}
                        className={cn(
                            'flex w-full items-center gap-2 rounded-sm pr-2.5 py-1.5 text-left text-[13px] transition-colors cursor-pointer',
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
                        <span className="flex-1 truncate">{node.name}</span>
                        <span className="text-[11px] tabular-nums text-ink-muted">
                            {node.totalCount}
                        </span>
                    </button>
                    {node.children.length > 0 && renderFolderTree(node.children, depth + 1)}
                </div>
            );
        });

    return (
        <>
            <Head title="Assets" />

            <StudioLayout
                activeSection="assets"
                noMainScroll
                contentClassName="p-0"
                breadcrumbs={breadcrumbs.map((crumb, idx) => ({
                    label: idx === 0 ? 'Assets' : crumb.label,
                    href:
                        idx < breadcrumbs.length - 1
                            ? crumb.path
                                ? `${assetsUrl}?folder=${encodeURIComponent(crumb.path)}`
                                : assetsUrl
                            : undefined,
                }))}
            >
                {/* Hidden multi-file & replace inputs */}
                <input
                    ref={fileInputRef}
                    type="file"
                    multiple
                    className="sr-only"
                    aria-label="Upload assets"
                    onChange={(e) => {
                        const files = Array.from(e.target.files ?? []);
                        e.target.value = '';
                        void enqueueUploads(files);
                    }}
                />
                <input
                    ref={replaceInputRef}
                    type="file"
                    className="sr-only"
                    aria-label="Replace selected asset"
                    onChange={(e) => {
                        const files = Array.from(e.target.files ?? []);
                        e.target.value = '';
                        if (files[0] && selectedAsset) {
                            void enqueueUploads([files[0]], selectedAsset.path);
                        }
                    }}
                />

                <div className="flex min-h-[calc(100vh-52px)] w-full">
                    {/* Left Folder Navigation Rail */}
                    <aside className="hidden w-[224px] shrink-0 flex-col border-r border-border bg-canvas/50 lg:flex">
                        <div className="flex-1 space-y-4 overflow-y-auto p-3">
                            <div className="space-y-0.5">
                                <button
                                    type="button"
                                    onClick={() => navigateFilters({ folder: '' })}
                                    className={cn(
                                        'flex w-full items-center gap-2 rounded-sm px-2.5 py-1.5 text-left text-[13px] transition-colors cursor-pointer',
                                        !props.filters.folder
                                            ? 'bg-accent-soft text-ink font-medium'
                                            : 'text-ink-secondary hover:bg-subtle hover:text-ink',
                                    )}
                                >
                                    <ImageIcon
                                        className={cn(
                                            'h-3.5 w-3.5 shrink-0',
                                            !props.filters.folder
                                                ? 'text-signal-strong'
                                                : 'text-ink-muted',
                                        )}
                                        strokeWidth={1.75}
                                    />
                                    <span className="flex-1 truncate">All assets</span>
                                    <span className="text-[11px] tabular-nums text-ink-muted">
                                        {summary.totalFiles}
                                    </span>
                                </button>
                            </div>

                            <div className="space-y-1">
                                <div className="px-2.5 text-[10.5px] font-semibold uppercase tracking-[0.06em] text-ink-muted">
                                    Folders
                                </div>
                                {folders.length > 0 ? (
                                    <div className="space-y-0.5">{renderFolderTree(folders)}</div>
                                ) : (
                                    <p className="px-2.5 py-1 text-[12px] text-ink-muted">
                                        No subfolders yet
                                    </p>
                                )}
                            </div>
                        </div>

                        <div className="border-t border-border p-3.5 text-[11.5px] text-ink-muted space-y-1">
                            <div className="font-mono text-[11px] text-ink truncate">
                                {summary.diskRootLabel}
                            </div>
                            <div className="flex items-center justify-between tabular-nums">
                                <span>
                                    {summary.totalFiles}{' '}
                                    {summary.totalFiles === 1 ? 'file' : 'files'}
                                </span>
                                <span>{summary.totalSizeLabel}</span>
                            </div>
                            <div className="text-[10.5px]">
                                Max {props.limits.maxUploadLabel} · {props.limits.maxMegapixels} MP
                            </div>
                        </div>
                    </aside>

                    {/* Center Asset Canvas (Dropzone + Toolbar + Grid/List) */}
                    <section
                        data-testid="assets-drop-stage"
                        onDragEnter={(e) => {
                            if (!props.permissions.canUpload) return;
                            if (Array.from(e.dataTransfer.types).includes('Files')) {
                                e.preventDefault();
                                dragDepthRef.current += 1;
                                setDragOverStage(true);
                            }
                        }}
                        onDragOver={(e) => {
                            if (!props.permissions.canUpload) return;
                            if (Array.from(e.dataTransfer.types).includes('Files')) {
                                e.preventDefault();
                            }
                        }}
                        onDragLeave={() => {
                            dragDepthRef.current = Math.max(0, dragDepthRef.current - 1);
                            if (dragDepthRef.current === 0) {
                                setDragOverStage(false);
                            }
                        }}
                        onDrop={(e) => {
                            dragDepthRef.current = 0;
                            setDragOverStage(false);
                            if (!props.permissions.canUpload) return;
                            const files = Array.from(e.dataTransfer.files ?? []);
                            if (files.length === 0) return;
                            e.preventDefault();
                            void enqueueUploads(files);
                        }}
                        className="relative flex min-w-0 flex-1 flex-col bg-canvas"
                    >
                        {/* Stage Header + Breadcrumbs (`frame:dcogwqss4l`, `frame:nrjqlojx8t`) */}
                        <div className="border-b border-border bg-surface px-6 py-4">
                            <div className="flex flex-wrap items-center justify-between gap-2">
                                <div className="space-y-0.5">
                                    {props.filters.folder && (
                                        <div className="flex items-center gap-1.5 text-[12px] text-ink-muted">
                                            {breadcrumbs.map((crumb, idx) => (
                                                <React.Fragment key={crumb.path || 'root'}>
                                                    {idx > 0 && (
                                                        <ChevronRight className="h-3 w-3 shrink-0" />
                                                    )}
                                                    <button
                                                        type="button"
                                                        onClick={() =>
                                                            navigateFilters({ folder: crumb.path })
                                                        }
                                                        className={cn(
                                                            'transition-colors hover:text-ink cursor-pointer',
                                                            idx === breadcrumbs.length - 1 &&
                                                                'font-medium text-ink',
                                                        )}
                                                    >
                                                        {crumb.label}
                                                    </button>
                                                </React.Fragment>
                                            ))}
                                        </div>
                                    )}
                                    <div className="flex flex-wrap items-baseline gap-2.5">
                                        <h1 className="text-[22px] font-semibold tracking-[-0.02em] text-ink">
                                            {props.filters.folder
                                                ? breadcrumbs[breadcrumbs.length - 1]?.label
                                                : 'Assets'}
                                        </h1>
                                        <span className="text-[12.5px] tabular-nums text-ink-muted">
                                            {summary.folderFiles}{' '}
                                            {summary.folderFiles === 1 ? 'file' : 'files'} ·{' '}
                                            {summary.folderSizeLabel}
                                        </span>
                                    </div>
                                </div>

                                <span className="inline-flex items-center rounded-sm border border-border bg-subtle px-2 py-0.5 font-mono text-[11.5px] text-ink-secondary">
                                    {summary.diskRootLabel}
                                </span>
                            </div>

                            {/* Action Row (`frame:dcogwqss4l`, `frame:37uxvq40fm`, `frame:nrjqlojx8t`) */}
                            {(aiAltTextReady ||
                                aiImagesReady ||
                                props.permissions.canCreateFolder ||
                                props.permissions.canUpload) && (
                                <div className="mt-3 flex flex-wrap items-center gap-2">
                                    {aiAltTextReady &&
                                        props.permissions.canEdit &&
                                        props.filters.mime !== 'audio' && (
                                            <Button
                                                type="button"
                                                variant="outline"
                                                size="sm"
                                                data-testid="assets-generate-alt-btn"
                                                onClick={() => setAltTextDialogOpen(true)}
                                                className="h-8 gap-1.5 text-[12.5px]"
                                            >
                                                <AiIcon
                                                    className="h-3.5 w-3.5 text-ai"
                                                    strokeWidth={1.75}
                                                    aria-hidden="true"
                                                />
                                                <span>
                                                    Generate alt text
                                                    {missingRasterAltCount > 0
                                                        ? ` (${missingRasterAltCount})`
                                                        : ''}
                                                </span>
                                            </Button>
                                        )}
                                    {props.permissions.canCreateFolder && (
                                        <Button
                                            type="button"
                                            variant="outline"
                                            size="sm"
                                            onClick={() => {
                                                setFolderError(null);
                                                setNewFolderName('');
                                                setFolderDialogOpen(true);
                                            }}
                                            className="h-8 gap-1.5 text-[12.5px]"
                                        >
                                            <FolderPlus className="h-3.5 w-3.5" strokeWidth={1.75} />
                                            <span>New folder</span>
                                        </Button>
                                    )}
                                    {aiImagesReady && props.permissions.canUpload && (
                                        <Button
                                            type="button"
                                            variant="outline"
                                            size="sm"
                                            data-testid="assets-generate-image-btn"
                                            onClick={openGenerateImageSlideout}
                                            className="h-8 gap-1.5 text-[12.5px]"
                                        >
                                            <AiIcon
                                                className="h-3.5 w-3.5 text-ai"
                                                strokeWidth={1.75}
                                                aria-hidden="true"
                                            />
                                            <span>Generate image</span>
                                        </Button>
                                    )}
                                    {props.permissions.canUpload && (
                                        <Button
                                            type="button"
                                            size="sm"
                                            onClick={() => fileInputRef.current?.click()}
                                            className="h-8 gap-1.5 text-[12.5px]"
                                        >
                                            <Upload className="h-3.5 w-3.5" strokeWidth={1.75} />
                                            <span>Upload</span>
                                        </Button>
                                    )}
                                </div>
                            )}

                            {/* Filter & View Toolbar */}
                            <div className="mt-3.5 flex flex-wrap items-center gap-2">
                                <div className="relative min-w-[200px] flex-1 max-w-sm">
                                    <Search
                                        className="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-ink-muted"
                                        strokeWidth={1.75}
                                    />
                                    <Input
                                        value={searchInput}
                                        onChange={(e) => handleSearchInputChange(e.target.value)}
                                        placeholder="Search filename, alt text, or caption…"
                                        aria-label="Search assets"
                                        className="h-8 pl-8 text-[12.5px]"
                                    />
                                </div>

                                <div className="flex flex-wrap items-center gap-1">
                                    {[
                                        { key: 'all', label: 'All' },
                                        { key: 'images', label: 'Images' },
                                        { key: 'documents', label: 'Documents' },
                                        { key: 'video', label: 'Video' },
                                        { key: 'audio', label: 'Audio' },
                                        ...(svgAllowed ? [{ key: 'svg', label: 'SVG' }] : []),
                                    ].map((pill) => {
                                        const active = props.filters.mime === pill.key;
                                        return (
                                            <button
                                                key={pill.key}
                                                type="button"
                                                onClick={() => navigateFilters({ mime: pill.key })}
                                                aria-pressed={active}
                                                className={cn(
                                                    'h-8 rounded-sm border px-2.5 text-[12px] font-medium transition-colors cursor-pointer',
                                                    active
                                                        ? 'border-signal-strong bg-row-selected text-ink font-medium'
                                                        : 'border-border bg-surface text-ink-secondary hover:bg-subtle hover:text-ink',
                                                )}
                                            >
                                                {pill.label}
                                            </button>
                                        );
                                    })}

                                    {props.filters.mime !== 'audio' && (
                                        <button
                                            type="button"
                                            onClick={() =>
                                                navigateFilters({
                                                    mime:
                                                        props.filters.mime === 'missing_alt'
                                                            ? 'all'
                                                            : 'missing_alt',
                                                })
                                            }
                                            aria-pressed={props.filters.mime === 'missing_alt'}
                                            className={cn(
                                                'inline-flex h-8 items-center gap-1.5 rounded-sm border px-2.5 text-[12px] font-medium transition-colors cursor-pointer',
                                                props.filters.mime === 'missing_alt'
                                                    ? 'border-warning-border bg-warning-soft text-draft'
                                                    : 'border-border bg-surface text-ink-secondary hover:bg-subtle hover:text-ink',
                                            )}
                                        >
                                            <span
                                                className="h-1.5 w-1.5 rounded-full bg-draft"
                                                aria-hidden="true"
                                            />
                                            <span>Missing alt text</span>
                                            <span className="tabular-nums text-[11px] opacity-80">
                                                {summary.missingAltCount}
                                            </span>
                                        </button>
                                    )}
                                </div>

                                <div className="ml-auto flex items-center gap-2">
                                    <NativeSelect
                                        aria-label="Sort assets"
                                        value={props.filters.sort}
                                        onChange={(e) =>
                                            navigateFilters({ sort: e.target.value })
                                        }
                                        className="h-8 rounded-sm pl-2.5 pr-7 text-[12px] font-normal cursor-pointer"
                                        iconClassName="right-2 h-3.5 w-3.5"
                                    >
                                        <option value="newest">Newest first</option>
                                        <option value="oldest">Oldest first</option>
                                        <option value="name">Name A–Z</option>
                                        <option value="size">Largest first</option>
                                    </NativeSelect>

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
                                </div>
                            </div>
                        </div>

                        {/* Grid / List Canvas */}
                        <div className="flex-1 overflow-y-auto p-6">
                            {assets.length === 0 ? (
                                <div className="flex min-h-[340px] flex-col items-center justify-center gap-3 rounded-lg border border-dashed border-border-strong bg-surface/60 px-6 py-12 text-center">
                                    <div className="grid h-11 w-11 place-items-center rounded-lg border border-border bg-subtle text-ink-muted">
                                        <ImageIcon className="h-5 w-5" strokeWidth={1.75} />
                                    </div>
                                    <div className="space-y-1">
                                        <p className="text-[14px] font-semibold text-ink">
                                            {props.filters.q || props.filters.mime !== 'all'
                                                ? 'No matching assets'
                                                : 'This folder is empty'}
                                        </p>
                                        <p className="max-w-sm text-[12.5px] text-ink-muted">
                                            {props.filters.q || props.filters.mime !== 'all'
                                                ? 'Try adjusting your search query or filter pills.'
                                                : 'Drag and drop images or documents anywhere on this canvas, or upload from your computer.'}
                                        </p>
                                    </div>
                                    <div className="flex items-center gap-2 pt-1">
                                        {(props.filters.q || props.filters.mime !== 'all') && (
                                            <Button
                                                type="button"
                                                variant="outline"
                                                size="sm"
                                                onClick={() => {
                                                    setSearchInput('');
                                                    searchInputRef.current = '';
                                                    navigateFilters({ q: '', mime: 'all' });
                                                }}
                                            >
                                                Clear filters
                                            </Button>
                                        )}
                                        {props.permissions.canUpload && (
                                            <Button
                                                type="button"
                                                size="sm"
                                                onClick={() => fileInputRef.current?.click()}
                                                className="gap-1.5"
                                            >
                                                <Upload className="h-3.5 w-3.5" strokeWidth={1.75} />
                                                <span>Upload files</span>
                                            </Button>
                                        )}
                                    </div>
                                </div>
                            ) : viewMode === 'grid' ? (
                                <div className="grid grid-cols-2 gap-4 lg:grid-cols-3">
                                    {assets.map((asset) => {
                                        const isSelected = asset.path === selectedPath;
                                        const thumbSrc = asset.thumbUrl ?? asset.url;
                                        return (
                                            <button
                                                key={asset.path}
                                                type="button"
                                                data-asset-tile={asset.path}
                                                aria-pressed={isSelected}
                                                onClick={() => setSelectedPath(asset.path)}
                                                onDoubleClick={() => {
                                                    if (asset.isImage) openFocalSlideout(asset);
                                                }}
                                                className={cn(
                                                    'group flex flex-col overflow-hidden rounded-lg border bg-surface text-left transition-all cursor-pointer focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-border-focus',
                                                    isSelected
                                                        ? 'border-signal-strong ring-2 ring-signal-strong/25 shadow-xs'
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
                                                                    ? 'h-full w-full object-contain p-4 transition-transform duration-200 group-hover:scale-[1.03]'
                                                                    : 'h-full w-full object-cover transition-transform duration-200 group-hover:scale-[1.02]'
                                                            }
                                                        />
                                                    ) : asset.category === 'audio' ? (
                                                        <div className="flex h-full w-full flex-col items-center justify-center gap-2 px-6 text-ink-muted">
                                                            <div
                                                                aria-hidden="true"
                                                                className="flex h-10 w-full max-w-[140px] items-center justify-center gap-[3px]"
                                                            >
                                                                {AUDIO_TILE_WAVEFORM_HEIGHTS.map(
                                                                    (h, idx) => (
                                                                        <span
                                                                            key={idx}
                                                                            style={{
                                                                                height: `${h}%`,
                                                                            }}
                                                                            className={cn(
                                                                                'w-[3px] rounded-full',
                                                                                isSelected
                                                                                    ? 'bg-ink-secondary'
                                                                                    : 'bg-border-strong',
                                                                            )}
                                                                        />
                                                                    ),
                                                                )}
                                                            </div>
                                                            <span className="font-mono text-[10.5px] uppercase tracking-wider text-ink-muted">
                                                                {extensionForAsset(asset)}
                                                            </span>
                                                        </div>
                                                    ) : asset.category === 'video' ? (
                                                        <div className="flex h-full w-full flex-col items-center justify-center gap-1.5 text-ink-muted">
                                                            <Film
                                                                className="h-7 w-7"
                                                                strokeWidth={1.5}
                                                            />
                                                            <span className="font-mono text-[10.5px] uppercase">
                                                                {extensionForAsset(asset)}
                                                            </span>
                                                        </div>
                                                    ) : (
                                                        <div className="flex h-full w-full flex-col items-center justify-center gap-1.5 text-ink-muted">
                                                            <FileText
                                                                className="h-7 w-7"
                                                                strokeWidth={1.5}
                                                            />
                                                            <span className="font-mono text-[10.5px] uppercase">
                                                                {extensionForAsset(asset)}
                                                            </span>
                                                        </div>
                                                    )}

                                                    {isSelected && (
                                                        <span
                                                            aria-hidden="true"
                                                            className="absolute left-2 top-2 grid h-4 w-4 place-items-center rounded-[3px] bg-signal text-on-signal shadow-xs"
                                                        >
                                                            <Check
                                                                className="h-3 w-3"
                                                                strokeWidth={2.5}
                                                            />
                                                        </span>
                                                    )}

                                                    {asset.missingAlt && (
                                                        <span
                                                            className={cn(
                                                                'absolute top-2 inline-flex items-center gap-1 rounded-xs border border-warning-border bg-surface/95 px-1.5 py-0.5 text-[10.5px] font-medium text-draft shadow-xs',
                                                                isSelected ? 'left-7' : 'left-2',
                                                            )}
                                                        >
                                                            No alt text
                                                        </span>
                                                    )}

                                                    {asset.isSvg && (
                                                        <span className="absolute right-2 top-2 rounded-xs border border-border bg-surface/90 px-1.5 py-0.5 font-mono text-[10px] font-medium text-ink-secondary">
                                                            SVG
                                                        </span>
                                                    )}
                                                </div>

                                                <div className="space-y-1 px-3 py-2.5">
                                                    <div
                                                        className="truncate text-[13px] font-medium text-ink"
                                                        title={asset.filename}
                                                    >
                                                        {truncateMiddleFilename(asset.filename)}
                                                    </div>
                                                    <div className="flex items-center justify-between gap-2 text-[11.5px] tabular-nums text-ink-muted">
                                                        <span className="truncate">
                                                            {asset.dimensions
                                                                ? `${asset.dimensions} · ${asset.sizeLabel}`
                                                                : asset.sizeLabel}
                                                        </span>
                                                        {asset.backlinkCount > 0 && (
                                                            <span className="inline-flex shrink-0 items-center gap-0.5 text-[11px] text-ink-secondary">
                                                                <Link2 className="h-3 w-3" />
                                                                <span>{asset.backlinkCount}</span>
                                                            </span>
                                                        )}
                                                    </div>
                                                </div>
                                            </button>
                                        );
                                    })}
                                </div>
                            ) : (
                                <div className="overflow-hidden rounded-lg border border-border bg-surface">
                                    <table className="w-full border-collapse text-left text-[13px]">
                                        <thead>
                                            <tr className="border-b border-border bg-subtle/50 text-[11px] font-semibold uppercase tracking-[0.05em] text-ink-muted">
                                                <th className="px-3.5 py-2.5">Asset</th>
                                                <th className="px-3.5 py-2.5">Dimensions</th>
                                                <th className="px-3.5 py-2.5">Size</th>
                                                <th className="px-3.5 py-2.5">Alt text</th>
                                                <th className="px-3.5 py-2.5">Used in</th>
                                                <th className="px-3.5 py-2.5 text-right">Updated</th>
                                            </tr>
                                        </thead>
                                        <tbody className="divide-y divide-border">
                                            {assets.map((asset) => {
                                                const isSelected = asset.path === selectedPath;
                                                const thumbSrc = asset.thumbUrl ?? asset.url;
                                                return (
                                                    <tr
                                                        key={asset.path}
                                                        data-asset-row={asset.path}
                                                        tabIndex={0}
                                                        aria-selected={isSelected}
                                                        onClick={() => setSelectedPath(asset.path)}
                                                        onKeyDown={(e) => {
                                                            if (e.key === 'Enter' || e.key === ' ') {
                                                                e.preventDefault();
                                                                setSelectedPath(asset.path);
                                                            }
                                                        }}
                                                        onDoubleClick={() => {
                                                            if (asset.isImage) {
                                                                openFocalSlideout(asset);
                                                            }
                                                        }}
                                                        className={cn(
                                                            'cursor-pointer transition-colors focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-border-focus',
                                                            isSelected
                                                                ? 'bg-row-selected [&>td:first-child]:shadow-[inset_3px_0_0_0_var(--signal)]'
                                                                : 'hover:bg-subtle/60',
                                                        )}
                                                    >
                                                        <td className="px-3.5 py-2.5">
                                                            <div className="flex items-center gap-3">
                                                                <div className="h-9 w-12 shrink-0 overflow-hidden rounded-xs border border-border bg-subtle">
                                                                    {asset.isImage ? (
                                                                        <img
                                                                            src={thumbSrc}
                                                                            alt={
                                                                                asset.alt ||
                                                                                asset.filename
                                                                            }
                                                                            className={
                                                                                asset.isSvg
                                                                                    ? 'h-full w-full object-contain p-1'
                                                                                    : 'h-full w-full object-cover'
                                                                            }
                                                                        />
                                                                    ) : asset.category === 'audio' ? (
                                                                        <div className="grid h-full w-full place-items-center text-ink-muted">
                                                                            <FileAudio className="h-4 w-4" />
                                                                        </div>
                                                                    ) : asset.category === 'video' ? (
                                                                        <div className="grid h-full w-full place-items-center text-ink-muted">
                                                                            <Film className="h-4 w-4" />
                                                                        </div>
                                                                    ) : (
                                                                        <div className="grid h-full w-full place-items-center text-ink-muted">
                                                                            <FileText className="h-4 w-4" />
                                                                        </div>
                                                                    )}
                                                                </div>
                                                                <div className="min-w-0">
                                                                    <div className="truncate font-medium text-ink">
                                                                        {asset.filename}
                                                                    </div>
                                                                    <div className="truncate font-mono text-[11px] text-ink-muted">
                                                                        {asset.path}
                                                                    </div>
                                                                </div>
                                                            </div>
                                                        </td>
                                                        <td className="px-3.5 py-2.5 font-mono text-[12px] tabular-nums text-ink-secondary">
                                                            {asset.dimensions ?? '—'}
                                                        </td>
                                                        <td className="px-3.5 py-2.5 font-mono text-[12px] tabular-nums text-ink-secondary">
                                                            {asset.sizeLabel}
                                                        </td>
                                                        <td className="px-3.5 py-2.5">
                                                            {asset.missingAlt ? (
                                                                <span className="inline-flex items-center gap-1 rounded-xs border border-warning-border bg-warning-soft px-1.5 py-0.5 text-[11px] font-medium text-draft">
                                                                    Missing
                                                                </span>
                                                            ) : asset.isImage ? (
                                                                <span className="max-w-[180px] truncate block text-[12px] text-ink-secondary">
                                                                    {asset.alt}
                                                                </span>
                                                            ) : (
                                                                <span className="text-[12px] text-ink-muted">
                                                                    —
                                                                </span>
                                                            )}
                                                        </td>
                                                        <td className="px-3.5 py-2.5 tabular-nums text-[12px] text-ink-secondary">
                                                            {asset.backlinkCount > 0
                                                                ? `${asset.backlinkCount} ${asset.backlinkCount === 1 ? 'item' : 'items'}`
                                                                : 'Unused'}
                                                        </td>
                                                        <td className="px-3.5 py-2.5 text-right text-[12px] text-ink-muted">
                                                            {asset.updatedLabel}
                                                        </td>
                                                    </tr>
                                                );
                                            })}
                                        </tbody>
                                    </table>
                                </div>
                            )}
                        </div>

                        {/* Full-stage Drag & Drop Upload Overlay (`frame:0etazl1bjs`) */}
                        {dragOverStage && (
                            <div
                                data-testid="assets-drop-overlay"
                                className="pointer-events-none absolute inset-4 z-20 flex flex-col items-center justify-center gap-2.5 rounded-xl border-2 border-dashed border-signal-strong bg-surface/92 text-center shadow-lg"
                            >
                                <div className="grid h-12 w-12 place-items-center rounded-full bg-accent-soft text-signal-strong">
                                    <Upload className="h-5 w-5" strokeWidth={1.75} />
                                </div>
                                <p className="text-[15px] font-semibold text-ink">
                                    Drop files to upload
                                </p>
                                <p className="text-[12.5px] text-ink-muted">
                                    Destination:{' '}
                                    <span className="font-mono text-ink">
                                        {props.filters.folder || 'public/assets'}
                                    </span>
                                </p>
                            </div>
                        )}
                    </section>

                    {/* Right Details Inspector (`336px`, `frame:bkceokbkna`) */}
                    <aside className="hidden w-[336px] shrink-0 flex-col border-l border-border bg-surface md:flex">
                        <div className="flex h-12 shrink-0 items-center justify-between border-b border-border px-4">
                            <span className="text-[12px] font-semibold uppercase tracking-[0.06em] text-ink-muted">
                                Details
                            </span>
                            {selectedAsset && selectedAsset.isImage && (
                                <Button
                                    type="button"
                                    variant="ghost"
                                    size="sm"
                                    onClick={() => openFocalSlideout(selectedAsset)}
                                    className="h-7 gap-1 px-2 text-[12px] text-ink-secondary hover:bg-subtle hover:text-ink"
                                >
                                    <Crosshair className="h-3.5 w-3.5" strokeWidth={1.75} />
                                    <span>Edit focal point</span>
                                </Button>
                            )}
                        </div>

                        {selectedAsset ? (
                            <div className="flex flex-1 flex-col gap-4 overflow-y-auto p-4">
                                {selectedAsset.category === 'audio' ? (
                                    <AudioTranscriptInspector
                                        asset={selectedAsset}
                                        cpPrefix={cpPrefix}
                                        canEdit={props.permissions.canEdit}
                                        aiTranscriptionEnabled={aiTranscriptionReady}
                                        onAssetUpdated={(updated) => {
                                            updateAssetInList(updated);
                                            router.reload({ only: ['assets', 'summary'] });
                                        }}
                                    />
                                ) : (
                                    <>
                                        {/* Preview box with focal-point marker */}
                                        <div className="group relative aspect-[16/10] w-full overflow-hidden rounded-md border border-border bg-subtle">
                                            {selectedAsset.isImage ? (
                                                <>
                                                    <img
                                                        src={
                                                            selectedAsset.previewUrl ??
                                                            selectedAsset.thumbUrl ??
                                                            selectedAsset.url
                                                        }
                                                        alt={
                                                            selectedAsset.alt ||
                                                            selectedAsset.filename
                                                        }
                                                        style={{
                                                            objectPosition: focalToObjectPosition(
                                                                selectedAsset.focalPoint,
                                                            ),
                                                        }}
                                                        className={
                                                            selectedAsset.isSvg
                                                                ? 'h-full w-full object-contain p-5'
                                                                : 'h-full w-full object-cover'
                                                        }
                                                    />
                                                    <button
                                                        type="button"
                                                        onClick={() =>
                                                            openFocalSlideout(selectedAsset)
                                                        }
                                                        aria-label={`Open focal point editor for ${selectedAsset.filename}`}
                                                        className="absolute inset-0 flex items-end justify-end bg-ink/0 p-2 opacity-0 transition-all group-hover:bg-ink/15 group-hover:opacity-100 cursor-pointer"
                                                    >
                                                        <span className="inline-flex items-center gap-1 rounded-sm bg-surface/95 px-2 py-1 text-[11px] font-medium text-ink shadow-xs">
                                                            <Crosshair className="h-3 w-3 text-signal-strong" />
                                                            <span>
                                                                Focal{' '}
                                                                {formatFocalLabel(
                                                                    selectedAsset.focalPoint,
                                                                )}
                                                            </span>
                                                        </span>
                                                    </button>
                                                </>
                                            ) : (
                                                <div className="flex h-full w-full flex-col items-center justify-center gap-1.5 text-ink-muted">
                                                    <FileText
                                                        className="h-8 w-8"
                                                        strokeWidth={1.5}
                                                    />
                                                    <span className="font-mono text-[11px] uppercase">
                                                        {extensionForAsset(selectedAsset)}
                                                    </span>
                                                </div>
                                            )}
                                        </div>

                                        {/* Filename + Path */}
                                        <div className="space-y-1">
                                            <div className="break-all text-[14px] font-semibold text-ink">
                                                {selectedAsset.filename}
                                            </div>
                                            <div className="flex items-center gap-1.5">
                                                <code className="flex-1 truncate rounded-xs bg-subtle px-1.5 py-0.5 font-mono text-[11px] text-ink-secondary">
                                                    {selectedAsset.path}
                                                </code>
                                                <button
                                                    type="button"
                                                    onClick={() =>
                                                        void handleCopyPath(selectedAsset.path)
                                                    }
                                                    aria-label="Copy asset path"
                                                    className="inline-flex h-6 w-6 shrink-0 items-center justify-center rounded-xs text-ink-muted hover:bg-subtle hover:text-ink cursor-pointer"
                                                >
                                                    <Copy
                                                        className="h-3 w-3"
                                                        strokeWidth={1.75}
                                                    />
                                                </button>
                                            </div>
                                        </div>

                                        {/* Technical specs */}
                                        <dl className="grid grid-cols-2 gap-x-3 gap-y-2 rounded-md border border-border bg-subtle/40 p-3 text-[12px]">
                                            <div>
                                                <dt className="text-[11px] text-ink-muted">
                                                    Dimensions
                                                </dt>
                                                <dd className="font-mono text-[12px] text-ink tabular-nums">
                                                    {selectedAsset.dimensions ?? '—'}
                                                </dd>
                                            </div>
                                            <div>
                                                <dt className="text-[11px] text-ink-muted">
                                                    File size
                                                </dt>
                                                <dd className="font-mono text-[12px] text-ink tabular-nums">
                                                    {selectedAsset.sizeLabel}
                                                </dd>
                                            </div>
                                            <div>
                                                <dt className="text-[11px] text-ink-muted">
                                                    MIME type
                                                </dt>
                                                <dd className="truncate font-mono text-[11.5px] text-ink">
                                                    {selectedAsset.mimeType}
                                                </dd>
                                            </div>
                                            <div>
                                                <dt className="text-[11px] text-ink-muted">
                                                    Focal point
                                                </dt>
                                                <dd className="font-mono text-[12px] text-ink tabular-nums">
                                                    {selectedAsset.isImage
                                                        ? formatFocalLabel(selectedAsset.focalPoint)
                                                        : '—'}
                                                </dd>
                                            </div>
                                        </dl>

                                        {/* Inline Metadata Form */}
                                        <form onSubmit={handleSaveInspectorMeta} className="space-y-3">
                                            <div className="space-y-1.5">
                                                <div className="flex items-center justify-between gap-2">
                                                    <Label
                                                        htmlFor="inspector-alt"
                                                        className="text-[12px] font-medium text-ink"
                                                    >
                                                        Alt text
                                                    </Label>
                                                    {selectedAsset.isRaster &&
                                                        aiAltTextReady &&
                                                        props.permissions.canEdit && (
                                                            <button
                                                                type="button"
                                                                disabled={generatingInlineAlt}
                                                                data-testid="inspector-generate-alt-btn"
                                                                onClick={() =>
                                                                    void handleGenerateInlineAlt()
                                                                }
                                                                className="inline-flex items-center gap-1 rounded-xs px-1.5 py-0.5 text-[11px] font-medium text-ink-secondary transition-colors hover:bg-subtle hover:text-ink disabled:opacity-50 cursor-pointer"
                                                            >
                                                                {generatingInlineAlt ? (
                                                                    <Loader2
                                                                        className="h-3 w-3 animate-spin text-ai"
                                                                        aria-hidden="true"
                                                                    />
                                                                ) : (
                                                                    <AiIcon
                                                                        className="h-3 w-3 text-ai"
                                                                        strokeWidth={1.75}
                                                                        aria-hidden="true"
                                                                    />
                                                                )}
                                                                <span>
                                                                    {generatingInlineAlt
                                                                        ? 'Drafting…'
                                                                        : 'Generate'}
                                                                </span>
                                                            </button>
                                                        )}
                                                </div>
                                                <Input
                                                    id="inspector-alt"
                                                    value={inspectorAlt}
                                                    onChange={(e) =>
                                                        setInspectorAlt(e.target.value)
                                                    }
                                                    disabled={!props.permissions.canEdit}
                                                    placeholder="Describe this asset for screen readers…"
                                                    className="h-8 text-[12.5px]"
                                                />
                                                {selectedAsset.isImage && !inspectorAlt.trim() && (
                                                    <p className="flex items-center gap-1 text-[11px] text-draft">
                                                        <AlertTriangle className="h-3 w-3 shrink-0" />
                                                        <span>
                                                            Recommended for accessibility &amp; SEO
                                                        </span>
                                                    </p>
                                                )}
                                            </div>

                                            <div className="space-y-1.5">
                                                <Label
                                                    htmlFor="inspector-caption"
                                                    className="text-[12px] font-medium text-ink"
                                                >
                                                    Caption
                                                </Label>
                                                <Input
                                                    id="inspector-caption"
                                                    value={inspectorCaption}
                                                    onChange={(e) =>
                                                        setInspectorCaption(e.target.value)
                                                    }
                                                    disabled={!props.permissions.canEdit}
                                                    placeholder="Optional figure caption…"
                                                    className="h-8 text-[12.5px]"
                                                />
                                            </div>

                                            <div className="space-y-1.5">
                                                <Label
                                                    htmlFor="inspector-credit"
                                                    className="text-[12px] font-medium text-ink"
                                                >
                                                    Credit
                                                </Label>
                                                <Input
                                                    id="inspector-credit"
                                                    value={inspectorCredit}
                                                    onChange={(e) =>
                                                        setInspectorCredit(e.target.value)
                                                    }
                                                    disabled={!props.permissions.canEdit}
                                                    placeholder="Photographer or source…"
                                                    className="h-8 text-[12.5px]"
                                                />
                                            </div>

                                            {props.permissions.canEdit && inspectorDirty && (
                                                <Button
                                                    type="submit"
                                                    size="sm"
                                                    disabled={savingMeta}
                                                    className="w-full"
                                                >
                                                    {savingMeta ? 'Saving…' : 'Save metadata'}
                                                </Button>
                                            )}
                                        </form>
                                    </>
                                )}

                                {/* Used in Backlinks */}
                                <div className="space-y-2 border-t border-border pt-3">
                                    <div className="flex items-center justify-between text-[11px] font-semibold uppercase tracking-[0.06em] text-ink-muted">
                                        <span>Used in</span>
                                        <span className="tabular-nums">
                                            {selectedAsset.backlinkCount}
                                        </span>
                                    </div>
                                    {selectedAsset.backlinks.length === 0 ? (
                                        <p className="text-[12px] text-ink-muted">
                                            Not referenced by any entries, globals, or navigations.
                                        </p>
                                    ) : (
                                        <ul className="space-y-1.5">
                                            {selectedAsset.backlinks.map((link) => (
                                                <li key={`${link.kind}-${link.id}`}>
                                                    {link.url ? (
                                                        <Link
                                                            href={link.url}
                                                            className="flex items-center justify-between gap-2 rounded-sm border border-border bg-subtle/40 px-2.5 py-2 text-[12px] transition-colors hover:border-border-strong hover:bg-subtle"
                                                        >
                                                            <div className="min-w-0">
                                                                <div className="truncate font-medium text-ink">
                                                                    {link.title}
                                                                </div>
                                                                <div className="truncate text-[11px] text-ink-muted">
                                                                    {link.contextLabel}
                                                                </div>
                                                            </div>
                                                            <div className="flex shrink-0 items-center gap-1.5">
                                                                {link.status && (
                                                                    <StatusChip
                                                                        status={link.status}
                                                                    />
                                                                )}
                                                                <ArrowUpRight className="h-3.5 w-3.5 text-ink-muted" />
                                                            </div>
                                                        </Link>
                                                    ) : (
                                                        <div className="rounded-sm border border-border bg-subtle/40 px-2.5 py-2 text-[12px]">
                                                            <div className="truncate font-medium text-ink">
                                                                {link.title}
                                                            </div>
                                                            <div className="truncate text-[11px] text-ink-muted">
                                                                {link.contextLabel}
                                                            </div>
                                                        </div>
                                                    )}
                                                </li>
                                            ))}
                                        </ul>
                                    )}
                                </div>

                                {/* Footer Actions */}
                                <div className="mt-auto flex flex-wrap items-center gap-2 border-t border-border pt-3">
                                    {props.permissions.canUpload && props.permissions.canEdit && (
                                        <Button
                                            type="button"
                                            variant="outline"
                                            size="sm"
                                            onClick={() => replaceInputRef.current?.click()}
                                            className="h-8 flex-1 gap-1.5 text-[12px]"
                                        >
                                            <RefreshCw className="h-3.5 w-3.5" strokeWidth={1.75} />
                                            <span>Replace</span>
                                        </Button>
                                    )}
                                    <Button
                                        asChild
                                        variant="outline"
                                        size="sm"
                                        className="h-8 flex-1 gap-1.5 text-[12px]"
                                    >
                                        <a href={selectedAsset.downloadUrl} download>
                                            <Download className="h-3.5 w-3.5" strokeWidth={1.75} />
                                            <span>Download</span>
                                        </a>
                                    </Button>
                                    {props.permissions.canDelete && (
                                        <Button
                                            type="button"
                                            variant="ghost"
                                            size="sm"
                                            onClick={() => {
                                                setDeleteTarget(selectedAsset);
                                                setDeleteBacklinks(selectedAsset.backlinks);
                                            }}
                                            aria-label={`Delete ${selectedAsset.filename}`}
                                            className="h-8 w-8 px-0 text-ink-muted hover:bg-danger-soft hover:text-danger"
                                        >
                                            <Trash2 className="h-3.5 w-3.5" strokeWidth={1.75} />
                                        </Button>
                                    )}
                                </div>
                            </div>
                        ) : (
                            <div className="flex flex-1 flex-col items-center justify-center p-6 text-center text-[12.5px] text-ink-muted">
                                Select an asset to inspect metadata, focal point, and usage.
                            </div>
                        )}
                    </aside>
                </div>

                {/* Floating Live Upload Queue (`frame:0etazl1bjs`) */}
                {uploadQueue.length > 0 && (
                    <div
                        data-testid="upload-progress-queue"
                        className="fixed bottom-5 right-5 z-40 w-[360px] max-w-[calc(100vw-32px)] overflow-hidden rounded-xl border border-border bg-surface shadow-lg"
                    >
                        <div className="flex items-center justify-between border-b border-border px-4 py-2.5">
                            <div className="flex items-center gap-2 text-[12.5px] font-semibold text-ink">
                                {activeUploadsCount > 0 ? (
                                    <Loader2 className="h-3.5 w-3.5 animate-spin text-signal-strong" />
                                ) : (
                                    <CheckCircle2 className="h-3.5 w-3.5 text-published" />
                                )}
                                <span>
                                    {activeUploadsCount > 0
                                        ? `Uploading ${activeUploadsCount} of ${uploadQueue.length} ${uploadQueue.length === 1 ? 'file' : 'files'}`
                                        : `${uploadQueue.filter((i) => i.status === 'done').length} of ${uploadQueue.length} uploaded`}
                                </span>
                            </div>
                            <div className="flex items-center gap-1">
                                <button
                                    type="button"
                                    onClick={() => setQueueMinimized((prev) => !prev)}
                                    className="rounded-xs px-1.5 py-0.5 text-[11px] text-ink-muted hover:bg-subtle hover:text-ink cursor-pointer"
                                >
                                    {queueMinimized ? 'Show' : 'Hide'}
                                </button>
                                {activeUploadsCount === 0 && (
                                    <button
                                        type="button"
                                        aria-label="Dismiss upload queue"
                                        onClick={() => setUploadQueue([])}
                                        className="inline-flex h-6 w-6 items-center justify-center rounded-xs text-ink-muted hover:bg-subtle hover:text-ink cursor-pointer"
                                    >
                                        <X className="h-3.5 w-3.5" />
                                    </button>
                                )}
                            </div>
                        </div>

                        {!queueMinimized && (
                            <ul className="max-h-60 divide-y divide-border overflow-y-auto">
                                {uploadQueue.map((item) => (
                                    <li key={item.id} className="space-y-1.5 px-4 py-2.5">
                                        <div className="flex items-center justify-between gap-2 text-[12px]">
                                            <span className="truncate font-medium text-ink">
                                                {item.filename}
                                            </span>
                                            <span className="shrink-0 font-mono text-[11px] tabular-nums text-ink-muted">
                                                {item.status === 'done'
                                                    ? item.sizeLabel
                                                    : item.status === 'error'
                                                      ? 'Failed'
                                                      : `${item.progress}%`}
                                            </span>
                                        </div>
                                        {item.status === 'error' ? (
                                            <p className="flex items-center gap-1 text-[11px] text-danger">
                                                <AlertCircle className="h-3 w-3 shrink-0" />
                                                <span className="truncate">
                                                    {item.errorMessage || 'Upload rejected.'}
                                                </span>
                                            </p>
                                        ) : (
                                            <div className="h-1.5 w-full overflow-hidden rounded-full bg-subtle">
                                                <div
                                                    style={{ width: `${item.progress}%` }}
                                                    className={cn(
                                                        'h-full rounded-full transition-all duration-150',
                                                        item.status === 'done'
                                                            ? 'bg-published'
                                                            : 'bg-signal',
                                                    )}
                                                />
                                            </div>
                                        )}
                                    </li>
                                ))}
                            </ul>
                        )}
                    </div>
                )}

                {/* New Folder Dialog (`480px`, no blur) */}
                <Dialog open={folderDialogOpen} onOpenChange={setFolderDialogOpen}>
                    <DialogContent className="max-w-[480px]">
                        <form onSubmit={handleCreateFolder}>
                            <DialogHeader>
                                <DialogTitle>New folder</DialogTitle>
                                <DialogDescription>
                                    {props.filters.folder
                                        ? `Create a subfolder inside ${props.filters.folder}.`
                                        : 'Create a top-level folder in your asset library.'}
                                </DialogDescription>
                            </DialogHeader>
                            <div className="space-y-2 py-4">
                                <Label htmlFor="new-folder-name">Folder name</Label>
                                <Input
                                    id="new-folder-name"
                                    value={newFolderName}
                                    onChange={(e) => setNewFolderName(e.target.value)}
                                    placeholder="e.g. editorial-2026"
                                    autoFocus
                                />
                                {folderError && (
                                    <p className="text-xs font-medium text-danger">{folderError}</p>
                                )}
                            </div>
                            <DialogFooter>
                                <Button
                                    type="button"
                                    variant="outline"
                                    disabled={creatingFolder}
                                    onClick={() => setFolderDialogOpen(false)}
                                >
                                    Cancel
                                </Button>
                                <Button type="submit" disabled={creatingFolder}>
                                    {creatingFolder ? 'Creating…' : 'Create folder'}
                                </Button>
                            </DialogFooter>
                        </form>
                    </DialogContent>
                </Dialog>

                {/* Backlink-Aware Delete Confirm Dialog (`480px`, no blur) */}
                <AlertDialog
                    open={Boolean(deleteTarget)}
                    onOpenChange={(open) => {
                        if (!open) {
                            setDeleteTarget(null);
                            setDeleteBacklinks([]);
                        }
                    }}
                >
                    <AlertDialogContent>
                        <AlertDialogHeader>
                            <div className="flex items-start gap-3.5">
                                <span
                                    className="grid h-9 w-9 shrink-0 place-items-center rounded-md border border-danger-border bg-danger-soft text-danger"
                                    aria-hidden="true"
                                >
                                    <AlertTriangle className="h-4 w-4" strokeWidth={1.75} />
                                </span>
                                <div className="space-y-1.5">
                                    <AlertDialogTitle>
                                        Delete &ldquo;{deleteTarget?.filename}&rdquo;?
                                    </AlertDialogTitle>
                                    <AlertDialogDescription>
                                        {deleteBacklinks.length > 0
                                            ? `This asset is currently referenced by ${deleteBacklinks.length} ${deleteBacklinks.length === 1 ? 'item' : 'items'}. Deleting it will leave broken media references until updated.`
                                            : 'This permanently removes the file and its .meta YAML sidecar from disk.'}
                                    </AlertDialogDescription>
                                </div>
                            </div>
                        </AlertDialogHeader>

                        {deleteBacklinks.length > 0 && (
                            <ul className="max-h-40 space-y-1 overflow-y-auto rounded-md border border-warning-border bg-warning-soft/50 p-2.5 text-[12px]">
                                {deleteBacklinks.map((bl) => (
                                    <li
                                        key={`${bl.kind}-${bl.id}`}
                                        className="flex items-center justify-between gap-2 text-ink"
                                    >
                                        <span className="truncate font-medium">{bl.title}</span>
                                        <span className="shrink-0 text-[11px] text-ink-muted">
                                            {bl.contextLabel}
                                        </span>
                                    </li>
                                ))}
                            </ul>
                        )}

                        <AlertDialogFooter>
                            <AlertDialogCancel disabled={deleting}>Cancel</AlertDialogCancel>
                            <AlertDialogAction
                                variant="destructive"
                                disabled={deleting}
                                onClick={(e) => {
                                    e.preventDefault();
                                    void handleConfirmDelete();
                                }}
                            >
                                {deleting
                                    ? 'Deleting…'
                                    : deleteBacklinks.length > 0
                                      ? 'Delete anyway'
                                      : 'Delete asset'}
                            </AlertDialogAction>
                        </AlertDialogFooter>
                    </AlertDialogContent>
                </AlertDialog>
            </StudioLayout>

            <GenerateAltTextDialog
                open={altTextDialogOpen}
                onOpenChange={setAltTextDialogOpen}
                cpPrefix={cpPrefix}
                folder={props.filters.folder ?? ''}
                recursive={isRecursive}
                missingAltCount={missingRasterAltCount}
                selectedAsset={selectedAsset}
                sites={props.sites ?? EMPTY_SITES}
                modelTier={props.ai?.modelTier ?? 'cheapest'}
                onStaged={() => {
                    router.reload({ only: ['assets', 'summary', 'aiPendingCount'] });
                }}
            />

            <SlideoutStackHost />
        </>
    );
}

export default function AssetsIndexPage() {
    return (
        <SlideoutStackProvider>
            <AssetsIndexContent />
        </SlideoutStackProvider>
    );
}
