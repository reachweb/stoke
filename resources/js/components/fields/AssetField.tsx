import * as React from 'react';
import { useOptionalPageProps } from '@/lib/optionalPage';
import {
    closestCenter,
    DndContext,
    KeyboardSensor,
    PointerSensor,
    useSensor,
    useSensors,
    type DragEndEvent,
} from '@dnd-kit/core';
import {
    arrayMove,
    SortableContext,
    sortableKeyboardCoordinates,
    useSortable,
    verticalListSortingStrategy,
} from '@dnd-kit/sortable';
import { CSS } from '@dnd-kit/utilities';
import {
    AlertTriangle,
    Crop,
    Crosshair,
    FileText,
    GripVertical,
    Image as ImageIcon,
    Loader2,
    Plus,
    Upload,
    X,
} from 'lucide-react';
import { toast } from 'sonner';
import { FieldWrapper } from '@/components/fields/FieldWrapper';
import type { FieldComponentProps } from '@/components/fields/types';
import { AssetDetailsPanel } from '@/components/media/AssetDetailsPanel';
import { CropImageDialog } from '@/components/media/CropImageDialog';
import { FocalPointDialog } from '@/components/media/FocalPointDialog';
import { MediaPickerModal } from '@/components/media/MediaPickerModal';
import { useOptionalSlideoutStack } from '@/components/studio/SlideoutStackContext';
import { Button } from '@/components/ui/button';
import { Dialog, DialogContent, DialogDescription, DialogTitle } from '@/components/ui/dialog';
import { uploadAssetFile, userHasAnyPermission } from '@/lib/assetApi';
import { resolveCpPrefixFromDom } from '@/lib/csrf';
import {
    DEFAULT_FOCAL_POINT_PERCENT,
    focalToObjectPosition,
    formatFocalLabel,
    isCroppableRasterAsset,
    isFocalPointSupported,
} from '@/lib/focalPoint';
import { cn } from '@/lib/utils';
import type { SharedPageProps } from '@/types/inertia';
import type { AssetItemDto } from '@/types/media';

function encodePathSegments(path: string): string {
    return path
        .split('/')
        .map((seg) => encodeURIComponent(seg))
        .join('/');
}

function buildFallbackAsset(path: string): AssetItemDto {
    const clean = path.trim().replace(/^\/+/, '');
    const parts = clean.split('/');
    const filename = parts[parts.length - 1] || clean;
    const folder = parts.length > 1 ? parts.slice(0, -1).join('/') : '';
    const ext = filename.includes('.') ? filename.split('.').pop()?.toLowerCase() ?? '' : '';
    const isSvg = ext === 'svg';
    const isRaster = ['png', 'jpg', 'jpeg', 'webp', 'gif'].includes(ext);
    const isAvif = ext === 'avif';
    const isImage = isSvg || isRaster || isAvif;
    const encoded = encodePathSegments(clean);
    const cpFileUrl = `${resolveCpPrefixFromDom()}/assets/file/${encoded}`;
    const thumbUrl = isRaster ? `/img/thumb/${encoded}` : isImage ? cpFileUrl : null;

    return {
        path: clean,
        filename,
        folder,
        disk: 'public',
        url: thumbUrl ?? cpFileUrl,
        thumbUrl,
        previewUrl: cpFileUrl,
        downloadUrl: `${cpFileUrl}?download=1`,
        mimeType: isSvg
            ? 'image/svg+xml'
            : isRaster || isAvif
              ? `image/${ext === 'jpg' ? 'jpeg' : ext}`
              : 'application/octet-stream',
        category: isImage ? 'image' : 'document',
        isImage,
        isRaster,
        isSvg,
        size: 0,
        sizeLabel: '',
        width: null,
        height: null,
        dimensions: null,
        alt: null,
        caption: null,
        credit: null,
        missingAlt: false,
        focalPoint: { ...DEFAULT_FOCAL_POINT_PERCENT },
        focalPointNormalized: [0.5, 0.5],
        updatedAt: null,
        updatedLabel: '',
        backlinkCount: 0,
        backlinks: [],
    };
}

function normalizeAssetPaths(value: unknown, isMultiple: boolean): string[] {
    if (isMultiple) {
        if (Array.isArray(value)) {
            return value
                .filter((v): v is string => typeof v === 'string' && v.trim().length > 0)
                .map((s) => s.trim().replace(/^\/+/, ''));
        }
        if (typeof value === 'string' && value.trim()) {
            return [value.trim().replace(/^\/+/, '')];
        }
        return [];
    }
    if (typeof value === 'string' && value.trim()) {
        return [value.trim().replace(/^\/+/, '')];
    }
    if (Array.isArray(value) && typeof value[0] === 'string' && value[0].trim()) {
        return [value[0].trim().replace(/^\/+/, '')];
    }
    return [];
}

interface AssetDetailsSlideoutContentProps {
    initialAsset: AssetItemDto;
    layerId: string;
    depth: number;
    canEdit: boolean;
    canUpload: boolean;
    onDirtyChange: (dirty: boolean, count?: number) => void;
    onRegisterSaveHandler: (fn: (() => Promise<boolean>) | undefined) => void;
    onAssetSaved: (updated: AssetItemDto) => void;
    onAssetCropped: (created: AssetItemDto) => void;
    onClose: () => void;
    /** Force-closes the slideout without prompting to discard edits to the replaced image. */
    onForceClose: () => void;
}

/**
 * Stateful body rendered inside the 480px Image Details slideout (`frame:gsb97bg36e`),
 * hosting `AssetDetailsPanel` plus stacked `FocalPointDialog` and `CropImageDialog`.
 */
function AssetDetailsSlideoutContent({
    initialAsset,
    layerId,
    depth,
    canEdit,
    canUpload,
    onDirtyChange,
    onRegisterSaveHandler,
    onAssetSaved,
    onAssetCropped,
    onClose,
    onForceClose,
}: AssetDetailsSlideoutContentProps) {
    const [currentAsset, setCurrentAsset] = React.useState<AssetItemDto>(initialAsset);
    const [focalOpen, setFocalOpen] = React.useState(false);
    const [focalOpener, setFocalOpener] = React.useState<HTMLElement | null>(null);
    const [cropOpen, setCropOpen] = React.useState(false);
    const [cropOpener, setCropOpener] = React.useState<HTMLElement | null>(null);

    return (
        <>
            <AssetDetailsPanel
                asset={currentAsset}
                variant="slideout"
                idPrefix={`slideout-${layerId}`}
                depth={depth}
                canEdit={canEdit}
                canUpload={canUpload}
                canDelete={false}
                onDirtyChange={onDirtyChange}
                onRegisterSaveHandler={onRegisterSaveHandler}
                onCancel={onClose}
                onSaved={(updated) => {
                    setCurrentAsset(updated);
                    onAssetSaved(updated);
                }}
                onOpenFocalPoint={(_asset, opener) => {
                    setFocalOpener(opener);
                    setFocalOpen(true);
                }}
                onOpenCrop={(_asset, opener) => {
                    setCropOpener(opener);
                    setCropOpen(true);
                }}
            />

            <FocalPointDialog
                open={focalOpen}
                onOpenChange={setFocalOpen}
                asset={currentAsset}
                canEdit={canEdit}
                openerElement={focalOpener}
                onSaved={(updated) => {
                    setCurrentAsset(updated);
                    onAssetSaved(updated);
                }}
            />

            <CropImageDialog
                open={cropOpen}
                onOpenChange={setCropOpen}
                asset={currentAsset}
                saveLabel="Save and use"
                openerElement={cropOpener}
                onCropped={(created) => {
                    onAssetCropped(created);
                    onDirtyChange(false, 0);
                    onForceClose();
                }}
            />
        </>
    );
}

interface AssetCardRowProps {
    asset: AssetItemDto;
    isMultiple: boolean;
    disabled?: boolean;
    canCrop: boolean;
    onOpenDetails: (asset: AssetItemDto, opener: HTMLElement | null) => void;
    onOpenFocalPoint: (asset: AssetItemDto, opener: HTMLElement | null) => void;
    onOpenCrop: (asset: AssetItemDto, opener: HTMLElement | null) => void;
    onReplace?: () => void;
    onRemove: () => void;
}

function AssetCardInner({
    asset,
    isMultiple,
    disabled,
    canCrop,
    onOpenDetails,
    onOpenFocalPoint,
    onOpenCrop,
    onReplace,
    onRemove,
    dragHandleProps,
    isDragging,
}: AssetCardRowProps & {
    dragHandleProps?: React.HTMLAttributes<HTMLButtonElement>;
    isDragging?: boolean;
}) {
    const thumbSrc = asset.thumbUrl ?? asset.previewUrl ?? asset.url;
    const showFocal = isFocalPointSupported(asset);
    const showCrop = !disabled && isCroppableRasterAsset(asset) && canCrop;

    return (
        <div
            data-asset-field-item={asset.path}
            className={cn(
                'flex items-start gap-3 rounded-md border border-border bg-surface p-3 shadow-2xs transition-colors',
                isDragging && 'border-signal-strong ring-2 ring-signal/20 shadow-md',
            )}
        >
            {isMultiple && !disabled && (
                <button
                    type="button"
                    aria-label={`Reorder ${asset.filename}`}
                    className="mt-1 inline-flex h-7 w-5 shrink-0 cursor-grab items-center justify-center rounded-xs text-ink-muted hover:bg-subtle hover:text-ink active:cursor-grabbing"
                    {...dragHandleProps}
                >
                    <GripVertical className="h-3.5 w-3.5" strokeWidth={1.75} />
                </button>
            )}

            {/* Clickable thumbnail opens 480px Image Details slideout (`frame:gsb97bg36e`) */}
            <button
                type="button"
                onClick={(e) => onOpenDetails(asset, e.currentTarget)}
                aria-label={`Open details for ${asset.filename}`}
                title="Open details"
                className="relative h-[68px] w-[108px] shrink-0 overflow-hidden rounded-sm border border-border bg-subtle cursor-pointer focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-border-focus"
            >
                {asset.isImage && thumbSrc ? (
                    <img
                        src={thumbSrc}
                        alt={asset.alt || asset.filename}
                        style={{
                            objectPosition: focalToObjectPosition(asset.focalPoint),
                        }}
                        className={
                            asset.isSvg
                                ? 'h-full w-full object-contain p-1.5'
                                : 'h-full w-full object-cover'
                        }
                    />
                ) : (
                    <div className="grid h-full w-full place-items-center text-ink-muted">
                        <FileText className="h-4 w-4" strokeWidth={1.75} />
                    </div>
                )}
            </button>

            <div className="min-w-0 flex-1 space-y-1">
                <div className="flex items-center gap-2">
                    <button
                        type="button"
                        onClick={(e) => onOpenDetails(asset, e.currentTarget)}
                        title="Open details"
                        className="truncate text-left text-[13.5px] font-medium text-ink underline decoration-transparent underline-offset-2 transition-colors hover:decoration-signal-strong cursor-pointer focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-border-focus"
                    >
                        {asset.filename}
                    </button>
                    {asset.missingAlt && (
                        <span className="inline-flex shrink-0 items-center gap-1 rounded-xs border border-warning-border bg-warning-soft px-1.5 py-0.5 text-[10px] font-medium text-draft">
                            <AlertTriangle className="h-2.5 w-2.5" />
                            <span>No alt</span>
                        </span>
                    )}
                </div>

                <div className="truncate font-mono text-[11.5px] tabular-nums text-ink-muted">
                    {[
                        asset.dimensions,
                        asset.sizeLabel,
                        showFocal ? `Focal point ${formatFocalLabel(asset.focalPoint)}` : null,
                    ]
                        .filter(Boolean)
                        .join(' · ') || asset.path}
                </div>

                {/* Action row under filename/meta (`frame:gsb97bg36e`) */}
                {!disabled && (
                    <div className="flex flex-wrap items-center gap-1.5 pt-1">
                        {showFocal && (
                            <Button
                                type="button"
                                variant="outline"
                                size="sm"
                                aria-haspopup="dialog"
                                onClick={(e) => onOpenFocalPoint(asset, e.currentTarget)}
                                aria-label={`Focal point for ${asset.filename}`}
                                className="h-7 gap-1.5 px-2.5 text-[12px]"
                            >
                                <Crosshair className="h-3 w-3" strokeWidth={1.75} aria-hidden="true" />
                                <span>Focal point</span>
                            </Button>
                        )}
                        {showCrop && (
                            <Button
                                type="button"
                                variant="outline"
                                size="sm"
                                aria-haspopup="dialog"
                                onClick={(e) => onOpenCrop(asset, e.currentTarget)}
                                aria-label={`Crop ${asset.filename}`}
                                className="h-7 gap-1.5 px-2.5 text-[12px]"
                            >
                                <Crop className="h-3 w-3" strokeWidth={1.75} aria-hidden="true" />
                                <span>Crop</span>
                            </Button>
                        )}
                        {onReplace && (
                            <Button
                                type="button"
                                variant="outline"
                                size="sm"
                                onClick={onReplace}
                                aria-label={`Replace ${asset.filename}`}
                                className="h-7 px-2.5 text-[12px]"
                            >
                                <span>Replace</span>
                            </Button>
                        )}
                        <button
                            type="button"
                            onClick={onRemove}
                            aria-label={`Remove ${asset.filename}`}
                            title="Remove"
                            className="inline-flex h-7 w-7 items-center justify-center rounded-sm text-ink-muted transition-colors hover:bg-subtle hover:text-danger cursor-pointer"
                        >
                            <X className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />
                        </button>
                    </div>
                )}
            </div>
        </div>
    );
}

function SortableAssetCard(props: AssetCardRowProps) {
    const { attributes, listeners, setNodeRef, transform, transition, isDragging } = useSortable({
        id: props.asset.path,
        disabled: props.disabled,
    });

    const style: React.CSSProperties = {
        transform: CSS.Transform.toString(transform),
        transition,
    };

    return (
        <div ref={setNodeRef} style={style}>
            <AssetCardInner
                {...props}
                isDragging={isDragging}
                dragHandleProps={{ ...attributes, ...listeners }}
            />
        </div>
    );
}

/**
 * Full Asset Field control (`T4.10`, redesigned in `V2.5` per `frame:gsb97bg36e`):
 * - Supports single (`string | null`) and multi-asset (`string[]`, `@dnd-kit/sortable`) modes
 * - Direct drag-drop upload to `POST /cp/assets/upload`
 * - Reusable `MediaPickerModal` (`frame:yum0w6hnzz`)
 * - Row actions: `Focal point` dialog, `Crop` dialog (`Save and use`), `Replace`, and Remove
 * - Clicking thumbnail or filename opens a 480px Image Details slideout (no Delete)
 */
export function AssetField({
    field,
    name,
    id,
    value,
    onChange,
    onBlur,
    error,
    disabled,
    context,
}: FieldComponentProps<unknown>) {
    const slideoutStack = useOptionalSlideoutStack();
    const pageProps = useOptionalPageProps<SharedPageProps>();
    const cpPrefix = (pageProps?.brand?.cpPrefix || resolveCpPrefixFromDom()).replace(/\/$/, '');
    const fileInputRef = React.useRef<HTMLInputElement | null>(null);

    const canUploadAssets =
        pageProps?.auth !== undefined
            ? userHasAnyPermission(pageProps.auth.user, ['assets.upload', 'assets.manage'])
            : !disabled;
    const canEditAssets =
        pageProps?.auth !== undefined
            ? userHasAnyPermission(pageProps.auth.user, ['assets.edit', 'assets.manage'])
            : !disabled;

    const isMultiple = Boolean(field.isMultiple);
    const maxFiles =
        typeof field.config?.max_files === 'number' && field.config.max_files > 0
            ? field.config.max_files
            : isMultiple
              ? undefined
              : 1;
    const defaultFolder =
        typeof field.config?.folder === 'string' ? field.config.folder.trim() : '';
    const dimensionsHint =
        typeof field.config?.dimensions === 'string' ? field.config.dimensions : undefined;
    const acceptConfig = Array.isArray(field.config?.accept)
        ? (field.config.accept as unknown[]).filter((v): v is string => typeof v === 'string')
        : [];
    const acceptMime: 'all' | 'images' | 'documents' =
        acceptConfig.length > 0 && acceptConfig.every((m) => m.startsWith('image/'))
            ? 'images'
            : 'all';

    const paths = React.useMemo(
        () => normalizeAssetPaths(value, isMultiple),
        [value, isMultiple],
    );
    const pathsRef = React.useRef(paths);
    pathsRef.current = paths;

    const [localAssets, setLocalAssets] = React.useState<Record<string, AssetItemDto>>({});
    const [pickerOpen, setPickerOpen] = React.useState(false);
    const [replaceIndex, setReplaceIndex] = React.useState<number | null>(null);
    const controlsRef = React.useRef<HTMLDivElement | null>(null);
    const [uploading, setUploading] = React.useState(false);
    const [dragOver, setDragOver] = React.useState(false);

    // Direct Focal Point & Crop dialogs triggered from row buttons
    const [focalTarget, setFocalTarget] = React.useState<{
        asset: AssetItemDto;
        opener: HTMLElement | null;
    } | null>(null);
    const [cropTarget, setCropTarget] = React.useState<{
        asset: AssetItemDto;
        index: number;
        opener: HTMLElement | null;
    } | null>(null);
    // Fallback details drawer when rendered outside SlideoutStackProvider
    const [inlineDetailsTarget, setInlineDetailsTarget] = React.useState<{
        asset: AssetItemDto;
        index: number;
    } | null>(null);

    const sensors = useSensors(
        useSensor(PointerSensor, { activationConstraint: { distance: 5 } }),
        useSensor(KeyboardSensor, { coordinateGetter: sortableKeyboardCoordinates }),
    );

    const resolveAsset = React.useCallback(
        (path: string): AssetItemDto => {
            return (
                localAssets[path] ??
                context?.assetsByPath?.[path] ??
                buildFallbackAsset(path)
            );
        },
        [context?.assetsByPath, localAssets],
    );

    const rememberAssets = React.useCallback(
        (items: AssetItemDto[]) => {
            setLocalAssets((prev) => {
                const next = { ...prev };
                for (const item of items) {
                    next[item.path] = item;
                }
                return next;
            });
            for (const item of items) {
                context?.onAssetSummaryUpdated?.(item);
            }
        },
        [context],
    );

    const emitPaths = React.useCallback(
        (nextPaths: string[]) => {
            if (isMultiple) {
                onChange(nextPaths);
            } else {
                onChange(nextPaths[0] ?? null);
            }
            onBlur?.();
        },
        [isMultiple, onBlur, onChange],
    );

    const applyCroppedAssetAtIndex = React.useCallback(
        (created: AssetItemDto, index: number) => {
            rememberAssets([created]);
            const current = pathsRef.current;
            if (isMultiple) {
                const next = current.map((p, idx) => (idx === index ? created.path : p));
                emitPaths(next);
            } else {
                emitPaths([created.path]);
            }
        },
        [emitPaths, isMultiple, rememberAssets],
    );

    const handleDirectUpload = React.useCallback(
        async (files: File[]) => {
            if (disabled || uploading || files.length === 0) return;

            const remaining = maxFiles ? Math.max(0, maxFiles - (isMultiple ? paths.length : 0)) : files.length;
            const batch = isMultiple ? files.slice(0, remaining) : files.slice(0, 1);
            if (batch.length === 0) {
                toast.error(`Maximum of ${maxFiles} assets reached.`);
                return;
            }

            setUploading(true);
            try {
                const uploaded: AssetItemDto[] = [];
                for (const file of batch) {
                    const res = await uploadAssetFile({
                        file,
                        folder: defaultFolder,
                        useFetch: true,
                    });
                    uploaded.push(res.asset);
                }
                if (uploaded.length > 0) {
                    rememberAssets(uploaded);
                    if (isMultiple) {
                        const next = [...paths];
                        for (const item of uploaded) {
                            if (!next.includes(item.path)) {
                                next.push(item.path);
                            }
                        }
                        emitPaths(next);
                    } else {
                        emitPaths([uploaded[0].path]);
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
        [defaultFolder, disabled, emitPaths, isMultiple, maxFiles, paths, rememberAssets, uploading],
    );

    const handleOpenDetails = React.useCallback(
        (asset: AssetItemDto, index: number, opener: HTMLElement | null) => {
            const subtitle =
                [asset.folder || null, asset.dimensions, asset.sizeLabel]
                    .filter(Boolean)
                    .join(' · ') || asset.path;

            if (slideoutStack) {
                slideoutStack.openCustomSlideout({
                    title: asset.filename,
                    subtitle,
                    parentTitle: context?.collectionTitle ?? field.display,
                    widthClass: 'max-w-[480px]',
                    editUrl: `${cpPrefix}/assets?select=${encodeURIComponent(asset.path)}`,
                    openerElement: opener,
                    renderContent: ({ layerId, depth, setDirty, registerSaveHandler, close }) => (
                        <AssetDetailsSlideoutContent
                            initialAsset={asset}
                            layerId={layerId}
                            depth={depth}
                            canEdit={!disabled && canEditAssets}
                            canUpload={!disabled && canUploadAssets}
                            onDirtyChange={setDirty}
                            onRegisterSaveHandler={registerSaveHandler}
                            onAssetSaved={(updated) => rememberAssets([updated])}
                            onAssetCropped={(created) => applyCroppedAssetAtIndex(created, index)}
                            onClose={close}
                            onForceClose={() => slideoutStack.forcePopLayer(layerId)}
                        />
                    ),
                });
                return;
            }
            setInlineDetailsTarget({ asset, index });
        },
        [
            applyCroppedAssetAtIndex,
            canEditAssets,
            canUploadAssets,
            context?.collectionTitle,
            cpPrefix,
            disabled,
            field.display,
            rememberAssets,
            slideoutStack,
        ],
    );

    const handleDragEnd = (event: DragEndEvent) => {
        const { active, over } = event;
        if (!over || active.id === over.id) return;
        const oldIndex = paths.indexOf(String(active.id));
        const newIndex = paths.indexOf(String(over.id));
        if (oldIndex === -1 || newIndex === -1) return;
        emitPaths(arrayMove(paths, oldIndex, newIndex));
    };

    const canAddMore = !disabled && (isMultiple ? !maxFiles || paths.length < maxFiles : paths.length === 0);
    const pickerMode = replaceIndex !== null || !isMultiple ? 'single' : 'multiple';

    return (
        <FieldWrapper
            id={id}
            name={name}
            label={field.display}
            handle={field.handle}
            fieldType={field.type}
            required={field.required}
            instructions={field.instructions}
            error={error}
            headerMeta={
                dimensionsHint ? (
                    <span>{dimensionsHint}</span>
                ) : isMultiple && maxFiles ? (
                    <span className="tabular-nums">
                        {paths.length} / {maxFiles}
                    </span>
                ) : undefined
            }
        >
            <input
                ref={fileInputRef}
                id={`${id}-upload`}
                type="file"
                multiple={isMultiple}
                accept={acceptConfig.length > 0 ? acceptConfig.join(',') : undefined}
                className="sr-only"
                onChange={(e) => {
                    const files = Array.from(e.target.files ?? []);
                    e.target.value = '';
                    void handleDirectUpload(files);
                }}
            />

            <div ref={controlsRef} className="space-y-2.5">
                {/* Filled asset card(s) */}
                {paths.length > 0 &&
                    (isMultiple ? (
                        <DndContext
                            sensors={sensors}
                            collisionDetection={closestCenter}
                            onDragEnd={handleDragEnd}
                        >
                            <SortableContext items={paths} strategy={verticalListSortingStrategy}>
                                <div className="space-y-2">
                                    {paths.map((assetPath, idx) => {
                                        const item = resolveAsset(assetPath);
                                        return (
                                            <SortableAssetCard
                                                key={assetPath}
                                                asset={item}
                                                isMultiple
                                                disabled={disabled}
                                                canCrop={canUploadAssets}
                                                onOpenDetails={(a, opener) =>
                                                    handleOpenDetails(a, idx, opener)
                                                }
                                                onOpenFocalPoint={(a, opener) =>
                                                    setFocalTarget({ asset: a, opener })
                                                }
                                                onOpenCrop={(a, opener) =>
                                                    setCropTarget({ asset: a, index: idx, opener })
                                                }
                                                onReplace={() => {
                                                    setReplaceIndex(idx);
                                                    setPickerOpen(true);
                                                }}
                                                onRemove={() =>
                                                    emitPaths(paths.filter((_, i) => i !== idx))
                                                }
                                            />
                                        );
                                    })}
                                </div>
                            </SortableContext>
                        </DndContext>
                    ) : (
                        <AssetCardInner
                            asset={resolveAsset(paths[0])}
                            isMultiple={false}
                            disabled={disabled}
                            canCrop={canUploadAssets}
                            onOpenDetails={(a, opener) => handleOpenDetails(a, 0, opener)}
                            onOpenFocalPoint={(a, opener) => setFocalTarget({ asset: a, opener })}
                            onOpenCrop={(a, opener) =>
                                setCropTarget({ asset: a, index: 0, opener })
                            }
                            onReplace={() => {
                                setReplaceIndex(0);
                                setPickerOpen(true);
                            }}
                            onRemove={() => emitPaths([])}
                        />
                    ))}

                {/* Dropzone / Add assets bar */}
                {canAddMore && (
                    <div
                        data-asset-dropzone={field.handle}
                        onDragOver={(e) => {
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
                            const files = Array.from(e.dataTransfer.files ?? []);
                            if (files.length === 0) return;
                            e.preventDefault();
                            void handleDirectUpload(files);
                        }}
                        className={cn(
                            'flex flex-col items-center justify-center gap-2.5 rounded-md border border-dashed px-4 py-5 text-center transition-colors',
                            dragOver
                                ? 'border-signal-strong bg-accent-soft/40'
                                : 'border-border-strong bg-subtle/40 hover:border-border-focus',
                            error && 'border-danger',
                        )}
                    >
                        {uploading ? (
                            <div className="flex items-center gap-2 text-xs text-ink-secondary">
                                <Loader2 className="h-4 w-4 animate-spin text-signal-strong" />
                                <span>Uploading asset…</span>
                            </div>
                        ) : (
                            <>
                                <div className="flex items-center gap-2 text-xs text-ink-muted">
                                    <ImageIcon className="h-4 w-4" strokeWidth={1.75} />
                                    <span>
                                        {paths.length > 0
                                            ? 'Drop more files here or browse library'
                                            : 'Drop a file here, upload, or choose from library'}
                                    </span>
                                </div>
                                <div className="flex flex-wrap items-center justify-center gap-2">
                                    <Button
                                        id={paths.length === 0 ? id : undefined}
                                        type="button"
                                        variant="outline"
                                        size="sm"
                                        onClick={() => {
                                            setReplaceIndex(null);
                                            setPickerOpen(true);
                                        }}
                                        className="h-8 gap-1.5 text-[12px]"
                                    >
                                        <Plus className="h-3.5 w-3.5" strokeWidth={1.75} />
                                        <span>
                                            {isMultiple ? 'Choose assets' : 'Choose from library'}
                                        </span>
                                    </Button>
                                    <Button
                                        type="button"
                                        variant="ghost"
                                        size="sm"
                                        onClick={() => fileInputRef.current?.click()}
                                        className="h-8 gap-1.5 text-[12px] text-ink-secondary"
                                    >
                                        <Upload className="h-3.5 w-3.5" strokeWidth={1.75} />
                                        <span>Upload file</span>
                                    </Button>
                                </div>
                            </>
                        )}
                    </div>
                )}
            </div>

            <MediaPickerModal
                open={pickerOpen}
                onOpenChange={(nextOpen) => {
                    setPickerOpen(nextOpen);
                    if (!nextOpen) setReplaceIndex(null);
                }}
                mode={pickerMode}
                maxSelection={pickerMode === 'single' ? 1 : maxFiles}
                acceptMime={acceptMime}
                initialFolder={defaultFolder}
                selectedPaths={
                    replaceIndex !== null && paths[replaceIndex] ? [paths[replaceIndex]] : paths
                }
                getReturnFocus={() => controlsRef.current?.querySelector('button')}
                title={
                    replaceIndex !== null
                        ? `Replace ${field.display}`
                        : isMultiple
                          ? `Select ${field.display}`
                          : `Choose ${field.display}`
                }
                confirmLabel={pickerMode === 'single' ? 'Select asset' : undefined}
                onSelect={(chosen) => {
                    rememberAssets(chosen);
                    if (replaceIndex !== null && chosen[0]) {
                        if (isMultiple) {
                            emitPaths(
                                paths.map((p, i) => (i === replaceIndex ? chosen[0].path : p)),
                            );
                        } else {
                            emitPaths([chosen[0].path]);
                        }
                        return;
                    }
                    if (isMultiple) {
                        const merged = chosen.map((c) => c.path);
                        emitPaths(maxFiles ? merged.slice(0, maxFiles) : merged);
                    } else if (chosen[0]) {
                        emitPaths([chosen[0].path]);
                    }
                }}
            />

            {/* Direct Focal Point Dialog (`frame:v759165x9i`) */}
            <FocalPointDialog
                open={Boolean(focalTarget)}
                onOpenChange={(nextOpen) => {
                    if (!nextOpen) setFocalTarget(null);
                }}
                asset={focalTarget?.asset ?? null}
                canEdit={!disabled && canEditAssets}
                openerElement={focalTarget?.opener ?? null}
                onSaved={(updated) => rememberAssets([updated])}
            />

            {/* Direct Crop Image Dialog (`frame:fc2xwsrfng`) */}
            <CropImageDialog
                open={Boolean(cropTarget)}
                onOpenChange={(nextOpen) => {
                    if (!nextOpen) setCropTarget(null);
                }}
                asset={cropTarget?.asset ?? null}
                saveLabel="Save and use"
                openerElement={cropTarget?.opener ?? null}
                getReturnFocus={() => controlsRef.current?.querySelector('button')}
                onCropped={(created) => {
                    if (cropTarget) {
                        applyCroppedAssetAtIndex(created, cropTarget.index);
                    }
                }}
            />

            {/* Fallback 480px Details Slideout when rendered outside SlideoutStackProvider */}
            {inlineDetailsTarget && (
                <Dialog
                    open
                    onOpenChange={(nextOpen) => {
                        if (!nextOpen) setInlineDetailsTarget(null);
                    }}
                >
                    <DialogContent
                        hideCloseButton
                        overlayClassName="z-[105] bg-scrim-light"
                        className="fixed inset-y-0 left-auto right-0 top-0 z-[106] flex h-full w-full max-w-[480px] translate-x-0 translate-y-0 flex-col gap-0 rounded-none rounded-l-lg border-y-0 border-r-0 border-l border-border bg-surface p-0 shadow-slideout"
                    >
                        <div className="flex shrink-0 items-center justify-between border-b border-border px-6 py-4">
                            <div className="min-w-0">
                                <DialogTitle className="truncate text-[17px] font-semibold text-ink">
                                    {inlineDetailsTarget.asset.filename}
                                </DialogTitle>
                                <DialogDescription className="truncate font-mono text-xs text-ink-muted">
                                    {inlineDetailsTarget.asset.path}
                                </DialogDescription>
                            </div>
                            <button
                                type="button"
                                onClick={() => setInlineDetailsTarget(null)}
                                aria-label="Close slideout"
                                className="inline-flex h-8 w-8 items-center justify-center rounded-md text-ink-muted hover:bg-subtle hover:text-ink cursor-pointer"
                            >
                                <X className="h-4 w-4" />
                            </button>
                        </div>
                        <AssetDetailsSlideoutContent
                            initialAsset={inlineDetailsTarget.asset}
                            layerId={`inline-${inlineDetailsTarget.asset.path}`}
                            depth={0}
                            canEdit={!disabled && canEditAssets}
                            canUpload={!disabled && canUploadAssets}
                            onDirtyChange={() => {}}
                            onRegisterSaveHandler={() => {}}
                            onAssetSaved={(updated) => rememberAssets([updated])}
                            onAssetCropped={(created) =>
                                applyCroppedAssetAtIndex(created, inlineDetailsTarget.index)
                            }
                            onClose={() => setInlineDetailsTarget(null)}
                            onForceClose={() => setInlineDetailsTarget(null)}
                        />
                    </DialogContent>
                </Dialog>
            )}
        </FieldWrapper>
    );
}
