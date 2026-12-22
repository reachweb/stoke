import * as React from 'react';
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
    Crosshair,
    FileText,
    GripVertical,
    Image as ImageIcon,
    Loader2,
    Plus,
    RefreshCw,
    Upload,
    X,
} from 'lucide-react';
import { toast } from 'sonner';
import { FieldWrapper } from '@/components/fields/FieldWrapper';
import type { FieldComponentProps } from '@/components/fields/types';
import { FocalPointEditor } from '@/components/media/FocalPointEditor';
import { MediaPickerModal } from '@/components/media/MediaPickerModal';
import { useOptionalSlideoutStack } from '@/components/studio/SlideoutStackContext';
import { Button } from '@/components/ui/button';
import { uploadAssetFile } from '@/lib/assetApi';
import { resolveCpPrefixFromDom } from '@/lib/csrf';
import {
    DEFAULT_FOCAL_POINT_PERCENT,
    focalToObjectPosition,
    formatFocalLabel,
} from '@/lib/focalPoint';
import { cn } from '@/lib/utils';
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
    const isRaster = ['png', 'jpg', 'jpeg', 'webp', 'gif', 'avif'].includes(ext);
    const isImage = isSvg || isRaster;
    const encoded = encodePathSegments(clean);
    const cpFileUrl = `${resolveCpPrefixFromDom()}/assets/file/${encoded}`;
    const thumbUrl = isRaster ? `/img/thumb/${encoded}` : isSvg ? cpFileUrl : null;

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
            : isRaster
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

interface AssetCardRowProps {
    asset: AssetItemDto;
    isMultiple: boolean;
    disabled?: boolean;
    onOpenFocalPoint: (asset: AssetItemDto) => void;
    onReplace?: () => void;
    onRemove: () => void;
}

function AssetCardInner({
    asset,
    isMultiple,
    disabled,
    onOpenFocalPoint,
    onReplace,
    onRemove,
    dragHandleProps,
    isDragging,
}: AssetCardRowProps & {
    dragHandleProps?: React.HTMLAttributes<HTMLButtonElement>;
    isDragging?: boolean;
}) {
    const thumbSrc = asset.thumbUrl ?? asset.previewUrl ?? asset.url;
    return (
        <div
            data-asset-field-item={asset.path}
            className={cn(
                'flex items-center gap-3 rounded-md border border-border bg-surface p-2.5 shadow-2xs transition-colors',
                isDragging && 'border-signal-strong ring-2 ring-signal/20 shadow-md',
            )}
        >
            {isMultiple && !disabled && (
                <button
                    type="button"
                    aria-label={`Reorder ${asset.filename}`}
                    className="inline-flex h-7 w-5 shrink-0 cursor-grab items-center justify-center rounded-xs text-ink-muted hover:bg-subtle hover:text-ink active:cursor-grabbing"
                    {...dragHandleProps}
                >
                    <GripVertical className="h-3.5 w-3.5" strokeWidth={1.75} />
                </button>
            )}

            <div className="relative h-14 w-[84px] shrink-0 overflow-hidden rounded-sm border border-border bg-subtle">
                {asset.isImage ? (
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
            </div>

            <div className="min-w-0 flex-1 space-y-0.5">
                <div className="flex items-center gap-2">
                    <span className="truncate text-[13px] font-medium text-ink">
                        {asset.filename}
                    </span>
                    {asset.missingAlt && (
                        <span className="inline-flex shrink-0 items-center gap-1 rounded-xs border border-warning-border bg-warning-soft px-1.5 py-0.5 text-[10px] font-medium text-draft">
                            <AlertTriangle className="h-2.5 w-2.5" />
                            <span>No alt</span>
                        </span>
                    )}
                </div>
                <div className="truncate font-mono text-[11px] text-ink-muted">
                    {[
                        asset.dimensions,
                        asset.sizeLabel,
                        asset.isImage ? `Focal ${formatFocalLabel(asset.focalPoint)}` : null,
                    ]
                        .filter(Boolean)
                        .join(' · ') || asset.path}
                </div>
                {asset.alt && (
                    <div className="truncate text-[11.5px] text-ink-secondary">{asset.alt}</div>
                )}
            </div>

            {!disabled && (
                <div className="flex shrink-0 items-center gap-1">
                    {asset.isImage && (
                        <Button
                            type="button"
                            variant="outline"
                            size="sm"
                            onClick={() => onOpenFocalPoint(asset)}
                            aria-label={`Edit focal point for ${asset.filename}`}
                            className="h-7 gap-1 px-2 text-[11.5px]"
                        >
                            <Crosshair className="h-3 w-3" strokeWidth={1.75} />
                            <span className="hidden sm:inline">Focal</span>
                        </Button>
                    )}
                    {!isMultiple && onReplace && (
                        <Button
                            type="button"
                            variant="outline"
                            size="sm"
                            onClick={onReplace}
                            aria-label={`Replace ${asset.filename}`}
                            className="h-7 gap-1 px-2 text-[11.5px]"
                        >
                            <RefreshCw className="h-3 w-3" strokeWidth={1.75} />
                            <span className="hidden sm:inline">Replace</span>
                        </Button>
                    )}
                    <button
                        type="button"
                        onClick={onRemove}
                        aria-label={`Remove ${asset.filename}`}
                        className="inline-flex h-7 w-7 items-center justify-center rounded-sm text-ink-muted transition-colors hover:bg-subtle hover:text-danger cursor-pointer"
                    >
                        <X className="h-3.5 w-3.5" strokeWidth={1.75} />
                    </button>
                </div>
            )}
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
 * Full Asset Field control (`T4.10`):
 * - Supports single (`string | null`) and multi-asset (`string[]`, `@dnd-kit/sortable`) modes
 * - Direct drag-drop upload to `POST /cp/assets/upload`
 * - Reusable `MediaPickerModal` (`frame:7fnqylbs1z`)
 * - Interactive `FocalPointEditor` (`frame:su27jj6i0z`) opened inside a `SlideoutDrawer`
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
    const fileInputRef = React.useRef<HTMLInputElement | null>(null);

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

    const [localAssets, setLocalAssets] = React.useState<Record<string, AssetItemDto>>({});
    const [pickerOpen, setPickerOpen] = React.useState(false);
    const controlsRef = React.useRef<HTMLDivElement | null>(null);
    const [uploading, setUploading] = React.useState(false);
    const [dragOver, setDragOver] = React.useState(false);
    const [inlineFocalAsset, setInlineFocalAsset] = React.useState<AssetItemDto | null>(null);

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

    const handleOpenFocalPoint = React.useCallback(
        (asset: AssetItemDto) => {
            if (slideoutStack) {
                slideoutStack.openCustomSlideout({
                    title: asset.filename,
                    subtitle: asset.path,
                    parentTitle: context?.collectionTitle ?? field.display,
                    renderContent: ({ layerId, depth, setDirty, registerSaveHandler, close }) => (
                        <FocalPointEditor
                            asset={asset}
                            layerId={layerId}
                            depth={depth}
                            canEdit={!disabled}
                            canDelete={false}
                            onDirtyChange={setDirty}
                            onRegisterSaveHandler={registerSaveHandler}
                            onSaved={(updated) => {
                                rememberAssets([updated]);
                            }}
                            onCancel={close}
                        />
                    ),
                });
                return;
            }
            setInlineFocalAsset(asset);
        },
        [context?.collectionTitle, disabled, field.display, rememberAssets, slideoutStack],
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
                                    {paths.map((assetPath) => {
                                        const item = resolveAsset(assetPath);
                                        return (
                                            <SortableAssetCard
                                                key={assetPath}
                                                asset={item}
                                                isMultiple
                                                disabled={disabled}
                                                onOpenFocalPoint={handleOpenFocalPoint}
                                                onRemove={() =>
                                                    emitPaths(paths.filter((p) => p !== assetPath))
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
                            onOpenFocalPoint={handleOpenFocalPoint}
                            onReplace={() => setPickerOpen(true)}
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
                                        onClick={() => setPickerOpen(true)}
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
                onOpenChange={setPickerOpen}
                mode={isMultiple ? 'multiple' : 'single'}
                maxSelection={maxFiles}
                acceptMime={acceptMime}
                initialFolder={defaultFolder}
                selectedPaths={paths}
                // The button that opened it is replaced once an asset is chosen.
                getReturnFocus={() => controlsRef.current?.querySelector('button')}
                title={isMultiple ? `Select ${field.display}` : `Choose ${field.display}`}
                confirmLabel={isMultiple ? undefined : 'Select asset'}
                onSelect={(chosen) => {
                    rememberAssets(chosen);
                    if (isMultiple) {
                        const merged = chosen.map((c) => c.path);
                        emitPaths(maxFiles ? merged.slice(0, maxFiles) : merged);
                    } else if (chosen[0]) {
                        emitPaths([chosen[0].path]);
                    }
                }}
            />

            {/* Fallback focal-point modal when AssetField renders outside SlideoutStackProvider */}
            {inlineFocalAsset && (
                <div
                    role="dialog"
                    aria-modal="true"
                    aria-label={`Focal point for ${inlineFocalAsset.filename}`}
                    className="fixed inset-0 z-[110] flex items-center justify-end"
                >
                    <div
                        aria-hidden="true"
                        onClick={() => setInlineFocalAsset(null)}
                        className="fixed inset-0 bg-scrim-light"
                    />
                    <div className="relative z-[111] flex h-full w-full max-w-[560px] flex-col border-l border-border bg-surface shadow-xl">
                        <FocalPointEditor
                            asset={inlineFocalAsset}
                            canEdit={!disabled}
                            canDelete={false}
                            onSaved={(updated) => {
                                rememberAssets([updated]);
                                setInlineFocalAsset(null);
                            }}
                            onCancel={() => setInlineFocalAsset(null)}
                        />
                    </div>
                </div>
            )}
        </FieldWrapper>
    );
}
