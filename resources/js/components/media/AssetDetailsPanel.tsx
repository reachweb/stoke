import * as React from 'react';
import { Link } from '@inertiajs/react';
import {
    AlertTriangle,
    ArrowUpRight,
    Copy,
    Crop,
    Crosshair,
    Download,
    FileText,
    Globe2,
    Info,
    ListTree,
    Loader2,
    RefreshCw,
    Tag,
    Trash2,
} from 'lucide-react';
import { toast } from 'sonner';
import { AiIcon } from '@/components/icons/AiIcon';
import { FocalCropPreview } from '@/components/media/FocalCropPreview';
import { StatusChip } from '@/components/studio/StatusChip';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Textarea } from '@/components/ui/textarea';
import { useSaveScope } from '@/hooks/useHotkeys';
import { updateAssetMeta } from '@/lib/assetApi';
import { resolveCpPrefixFromDom } from '@/lib/csrf';
import {
    formatFocalLabel,
    friendlyAssetTypeLabel,
    isCroppableRasterAsset,
    isFocalPointSupported,
} from '@/lib/focalPoint';
import { cn } from '@/lib/utils';
import type { AssetItemDto } from '@/types/media';

function backlinkIcon(kind: string) {
    switch (kind) {
        case 'global':
            return Globe2;
        case 'navigation':
            return ListTree;
        case 'term':
            return Tag;
        default:
            return FileText;
    }
}

function extensionLabel(asset: AssetItemDto): string {
    const dot = asset.filename.lastIndexOf('.');
    if (dot > 0 && dot < asset.filename.length - 1) {
        return asset.filename.slice(dot + 1).toUpperCase();
    }
    return asset.category.toUpperCase();
}

export interface AssetDetailsPanelProps {
    asset: AssetItemDto;
    /** `'sidebar'` for the 336px Assets inspector (`frame:zg3mdsjdys`), `'slideout'` for the 480px Image field details slideout (`frame:gsb97bg36e`). */
    variant: 'sidebar' | 'slideout';
    canEdit: boolean;
    canUpload: boolean;
    canDelete?: boolean;
    /** Optional unique ID prefix for form inputs & save scope. */
    idPrefix?: string;
    /** Slideout depth for LIFO `⌘S` save scope priority (`10 + depth`). */
    depth?: number;
    metaEndpoint?: string;
    /** Optional AI alt-text generation trigger (Assets sidebar only). */
    aiAltTextReady?: boolean;
    generatingInlineAlt?: boolean;
    onGenerateInlineAlt?: (onDraft: (alt: string, caption?: string | null) => void) => void;
    /** Optional copy-path button callback (Assets sidebar). */
    onCopyPath?: (path: string) => void;
    /** Opens the Focal point dialog (`opener` is the button that triggered it). */
    onOpenFocalPoint: (asset: AssetItemDto, opener: HTMLElement | null) => void;
    /** Opens the Crop image dialog (`opener` is the button that triggered it). */
    onOpenCrop: (asset: AssetItemDto, opener: HTMLElement | null) => void;
    /** Assets sidebar footer actions (omitted in `slideout` variant). */
    onReplace?: () => void;
    onRequestDelete?: (asset: AssetItemDto) => void;
    /** Slideout dirty/save/cancel hooks. */
    onDirtyChange?: (dirty: boolean, count?: number) => void;
    onRegisterSaveHandler?: (fn: (() => Promise<boolean>) | undefined) => void;
    onCancel?: () => void;
    /** Called after `PUT /cp/assets/meta` succeeds. */
    onSaved?: (updated: AssetItemDto) => void;
}

/**
 * Shared image details form used by both the Assets Details sidebar (`frame:zg3mdsjdys`)
 * and the Entry Editor's 480px Image Details slideout (`frame:gsb97bg36e`).
 */
export function AssetDetailsPanel({
    asset,
    variant,
    canEdit,
    canUpload,
    canDelete = false,
    idPrefix = variant,
    depth = 0,
    metaEndpoint = `${resolveCpPrefixFromDom()}/assets/meta`,
    aiAltTextReady = false,
    generatingInlineAlt = false,
    onGenerateInlineAlt,
    onCopyPath,
    onOpenFocalPoint,
    onOpenCrop,
    onReplace,
    onRequestDelete,
    onDirtyChange,
    onRegisterSaveHandler,
    onCancel,
    onSaved,
}: AssetDetailsPanelProps) {
    const [alt, setAlt] = React.useState(asset.alt ?? '');
    const [caption, setCaption] = React.useState(asset.caption ?? '');
    const [credit, setCredit] = React.useState(asset.credit ?? '');
    const [saving, setSaving] = React.useState(false);

    const [baseline, setBaseline] = React.useState({
        path: asset.path,
        alt: asset.alt ?? '',
        caption: asset.caption ?? '',
        credit: asset.credit ?? '',
    });
    const baselineRef = React.useRef(baseline);
    baselineRef.current = baseline;

    React.useEffect(() => {
        const prev = baselineRef.current;
        const nextAlt = asset.alt ?? '';
        const nextCaption = asset.caption ?? '';
        const nextCredit = asset.credit ?? '';
        const pathChanged = prev.path !== asset.path;
        if (
            pathChanged ||
            (alt === prev.alt && caption === prev.caption && credit === prev.credit)
        ) {
            setAlt(nextAlt);
            setCaption(nextCaption);
            setCredit(nextCredit);
        }
        const nextBase = {
            path: asset.path,
            alt: nextAlt,
            caption: nextCaption,
            credit: nextCredit,
        };
        baselineRef.current = nextBase;
        setBaseline(nextBase);
    }, [asset.path, asset.alt, asset.caption, asset.credit]); // eslint-disable-line react-hooks/exhaustive-deps

    const dirtyCount = React.useMemo(() => {
        let count = 0;
        if (alt !== baseline.alt) count += 1;
        if (caption !== baseline.caption) count += 1;
        if (credit !== baseline.credit) count += 1;
        return count;
    }, [alt, baseline.alt, baseline.caption, baseline.credit, caption, credit]);

    const isDirty = dirtyCount > 0;

    const onDirtyChangeRef = React.useRef(onDirtyChange);
    onDirtyChangeRef.current = onDirtyChange;
    const onRegisterSaveHandlerRef = React.useRef(onRegisterSaveHandler);
    onRegisterSaveHandlerRef.current = onRegisterSaveHandler;
    const onSavedRef = React.useRef(onSaved);
    onSavedRef.current = onSaved;

    React.useEffect(() => {
        onDirtyChangeRef.current?.(isDirty, dirtyCount);
    }, [dirtyCount, isDirty]);

    const submitSave = React.useCallback(async (): Promise<boolean> => {
        if (!canEdit || saving) return false;
        setSaving(true);
        try {
            const res = await updateAssetMeta({
                path: asset.path,
                alt,
                caption,
                credit,
                metaUrl: metaEndpoint,
            });
            const nextBase = {
                path: res.asset.path,
                alt: res.asset.alt ?? '',
                caption: res.asset.caption ?? '',
                credit: res.asset.credit ?? '',
            };
            setBaseline(nextBase);
            setAlt(nextBase.alt);
            setCaption(nextBase.caption);
            setCredit(nextBase.credit);
            onDirtyChangeRef.current?.(false, 0);
            toast.success(res.message);
            onSavedRef.current?.(res.asset);
            return true;
        } catch (err) {
            toast.error(err instanceof Error ? err.message : 'Could not save asset details.');
            return false;
        } finally {
            setSaving(false);
        }
    }, [alt, asset.path, canEdit, caption, credit, metaEndpoint, saving]);

    React.useEffect(() => {
        onRegisterSaveHandlerRef.current?.(submitSave);
        return () => onRegisterSaveHandlerRef.current?.(undefined);
    }, [submitSave]);

    useSaveScope({
        scopeId: `asset-details-${idPrefix}-${asset.path}`,
        priority: variant === 'slideout' ? 10 + depth : 5,
        isDirty,
        isSaving: saving,
        enabled: canEdit && variant === 'slideout',
        onSave: async () => {
            await submitSave();
        },
    });

    const showFocalBtn = isFocalPointSupported(asset);
    const showCropBtn = isCroppableRasterAsset(asset) && canUpload;
    const previewSrc = asset.previewUrl ?? asset.thumbUrl ?? asset.url;
    const srcW = asset.width && asset.width > 0 ? asset.width : 1200;
    const srcH = asset.height && asset.height > 0 ? asset.height : 900;
    const previewAspect = variant === 'sidebar' ? 4 / 3 : 16 / 10;
    const factsSummary = [asset.folder || null, asset.dimensions, asset.sizeLabel]
        .filter(Boolean)
        .join(' · ');

    const bodyContent = (
        <div
            className={cn(
                'flex-1 overflow-y-auto',
                variant === 'sidebar' ? 'divide-y divide-border' : 'space-y-5 px-6 py-5',
            )}
        >
            {/* Shared-asset notice (`frame:gsb97bg36e`) */}
            {variant === 'slideout' && (
                <p className="flex items-start gap-2 rounded-md border border-border bg-subtle/60 px-3 py-2 text-[12px] leading-[18px] text-ink-secondary">
                    <Info
                        className="mt-0.5 h-3.5 w-3.5 shrink-0 text-ink-muted"
                        strokeWidth={1.75}
                        aria-hidden="true"
                    />
                    <span>These details belong to the image and apply everywhere it&apos;s used.</span>
                </p>
            )}

            {/* Preview + Always-Visible Focal Point & Crop Buttons */}
            <div className={cn(variant === 'sidebar' ? 'p-4' : '')}>
                {asset.isImage && previewSrc ? (
                    <FocalCropPreview
                        src={previewSrc}
                        alt={alt || asset.filename}
                        srcWidth={srcW}
                        srcHeight={srcH}
                        targetAspect={previewAspect}
                        focal={asset.focalPoint}
                        showFocalMarker={asset.isRaster}
                        isSvg={asset.isSvg}
                        className="w-full rounded-md"
                    />
                ) : (
                    <div
                        style={{ aspectRatio: String(previewAspect) }}
                        className="flex w-full flex-col items-center justify-center gap-1.5 rounded-md border border-border bg-subtle text-ink-muted"
                    >
                        <FileText className="h-8 w-8" strokeWidth={1.5} />
                        <span className="font-mono text-[11px] uppercase">
                            {extensionLabel(asset)}
                        </span>
                    </div>
                )}

                {(showFocalBtn || showCropBtn) && (
                    <div
                        data-testid={`${variant}-preview-actions`}
                        className={cn(
                            'mt-3 grid gap-2',
                            showFocalBtn && showCropBtn ? 'grid-cols-2' : 'grid-cols-1',
                        )}
                    >
                        {showFocalBtn && (
                            <Button
                                type="button"
                                variant="outline"
                                size="sm"
                                aria-haspopup="dialog"
                                onClick={(e) => onOpenFocalPoint(asset, e.currentTarget)}
                                className="h-8 w-full gap-1.5 text-[13px]"
                            >
                                <Crosshair className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />
                                <span>Focal point</span>
                            </Button>
                        )}
                        {showCropBtn && (
                            <Button
                                type="button"
                                variant="outline"
                                size="sm"
                                aria-haspopup="dialog"
                                onClick={(e) => onOpenCrop(asset, e.currentTarget)}
                                className="h-8 w-full gap-1.5 text-[13px]"
                            >
                                <Crop className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />
                                <span>Crop</span>
                            </Button>
                        )}
                    </div>
                )}

                {/* Filename + folder/dimensions/size (sidebar shows here; slideout shows in header) */}
                {variant === 'sidebar' && (
                    <div className="mt-3 space-y-1">
                        <div className="flex items-start justify-between gap-1.5">
                            <div className="break-all text-[14px] font-semibold leading-snug text-ink">
                                {asset.filename}
                            </div>
                            {onCopyPath && (
                                <button
                                    type="button"
                                    onClick={() => onCopyPath(asset.path)}
                                    aria-label="Copy asset path"
                                    title="Copy asset path"
                                    className="inline-flex h-6 w-6 shrink-0 items-center justify-center rounded-xs text-ink-muted hover:bg-subtle hover:text-ink cursor-pointer"
                                >
                                    <Copy className="h-3 w-3" strokeWidth={1.75} />
                                </button>
                            )}
                        </div>
                        {factsSummary && (
                            <div className="font-mono text-[11.5px] tabular-nums text-ink-muted">
                                {factsSummary}
                            </div>
                        )}
                    </div>
                )}
            </div>

            {/* Slideout Facts Grid sits between actions and Alt text (`frame:gsb97bg36e`) */}
            {variant === 'slideout' && (
                <dl className="grid grid-cols-[auto_1fr_auto_1fr] gap-x-4 gap-y-2 border-y border-border py-3 text-[12.5px]">
                    <dt className="text-ink-muted">Type</dt>
                    <dd className="text-ink">{friendlyAssetTypeLabel(asset.mimeType)}</dd>
                    <dt className="text-ink-muted">Updated</dt>
                    <dd className="font-mono text-[12px] tabular-nums text-ink">
                        {asset.updatedLabel || '—'}
                    </dd>
                    {asset.isRaster && (
                        <>
                            <dt className="text-ink-muted">Focal point</dt>
                            <dd className="font-mono text-[12px] tabular-nums text-ink">
                                {formatFocalLabel(asset.focalPoint)}
                            </dd>
                        </>
                    )}
                    {asset.dimensions && (
                        <>
                            <dt className="text-ink-muted">Dimensions</dt>
                            <dd className="font-mono text-[12px] tabular-nums text-ink">
                                {asset.dimensions}
                            </dd>
                        </>
                    )}
                </dl>
            )}

            {/* Metadata Form: Alt text, Caption, Credit */}
            <form
                id={`${idPrefix}-meta-form`}
                onSubmit={(e) => {
                    e.preventDefault();
                    void submitSave();
                }}
                className={cn(variant === 'sidebar' ? 'space-y-3.5 p-4' : 'space-y-4')}
            >
                <div className="space-y-1.5">
                    <div className="flex items-center justify-between gap-2">
                        <Label
                            htmlFor={`${idPrefix}-alt`}
                            className="text-[13px] font-medium text-ink"
                        >
                            Alt text
                        </Label>
                        <div className="flex items-center gap-2">
                            {asset.isRaster &&
                                aiAltTextReady &&
                                canEdit &&
                                onGenerateInlineAlt && (
                                    <button
                                        type="button"
                                        disabled={generatingInlineAlt}
                                        data-testid="inspector-generate-alt-btn"
                                        onClick={() =>
                                            onGenerateInlineAlt((nextAlt, nextCaption) => {
                                                setAlt(nextAlt);
                                                if (nextCaption) {
                                                    setCaption((prev) =>
                                                        prev.trim() ? prev : nextCaption,
                                                    );
                                                }
                                            })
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
                                        <span>{generatingInlineAlt ? 'Drafting…' : 'Generate'}</span>
                                    </button>
                                )}
                            <span className="font-mono text-[11.5px] tabular-nums text-ink-muted">
                                {alt.length} / 125
                            </span>
                        </div>
                    </div>
                    <Textarea
                        id={`${idPrefix}-alt`}
                        value={alt}
                        onChange={(e) => setAlt(e.target.value)}
                        disabled={!canEdit || saving}
                        placeholder="Describe what's in the image for screen readers…"
                        rows={2}
                        className="min-h-[64px] resize-y text-[13px] leading-5"
                    />
                    {asset.isImage && !alt.trim() && asset.missingAlt && (
                        <p className="flex items-center gap-1 text-[11px] text-draft">
                            <AlertTriangle className="h-3 w-3 shrink-0" aria-hidden="true" />
                            <span>Recommended for accessibility &amp; SEO</span>
                        </p>
                    )}
                </div>

                <div
                    className={cn(
                        variant === 'slideout'
                            ? 'grid grid-cols-1 gap-3 sm:grid-cols-2'
                            : 'space-y-3.5',
                    )}
                >
                    <div className="space-y-1.5">
                        <div className="flex items-center justify-between gap-2">
                            <Label
                                htmlFor={`${idPrefix}-caption`}
                                className="text-[13px] font-medium text-ink"
                            >
                                Caption
                            </Label>
                            <span className="text-[12px] text-ink-muted">Optional</span>
                        </div>
                        <Input
                            id={`${idPrefix}-caption`}
                            value={caption}
                            onChange={(e) => setCaption(e.target.value)}
                            disabled={!canEdit || saving}
                            placeholder="Optional figure caption…"
                            className="h-9 text-[13px]"
                        />
                    </div>

                    <div className="space-y-1.5">
                        <div className="flex items-center justify-between gap-2">
                            <Label
                                htmlFor={`${idPrefix}-credit`}
                                className="text-[13px] font-medium text-ink"
                            >
                                Credit
                            </Label>
                            <span className="text-[12px] text-ink-muted">Optional</span>
                        </div>
                        <Input
                            id={`${idPrefix}-credit`}
                            value={credit}
                            onChange={(e) => setCredit(e.target.value)}
                            disabled={!canEdit || saving}
                            placeholder="Photographer or source…"
                            className="h-9 text-[13px]"
                        />
                    </div>
                </div>

                {variant === 'sidebar' && canEdit && isDirty && (
                    <Button type="submit" size="sm" disabled={saving} className="w-full">
                        {saving ? 'Saving…' : 'Save metadata'}
                    </Button>
                )}
            </form>

            {/* Sidebar Facts Grid (`frame:zg3mdsjdys`) */}
            {variant === 'sidebar' && (
                <div className="p-4">
                    <dl className="grid grid-cols-[96px_1fr] gap-y-2 text-[12.5px]">
                        <dt className="text-ink-muted">Type</dt>
                        <dd className="text-ink">{friendlyAssetTypeLabel(asset.mimeType)}</dd>
                        {asset.isRaster && (
                            <>
                                <dt className="text-ink-muted">Focal point</dt>
                                <dd className="font-mono text-[12px] tabular-nums text-ink">
                                    {formatFocalLabel(asset.focalPoint)}
                                </dd>
                            </>
                        )}
                        <dt className="text-ink-muted">Updated</dt>
                        <dd className="font-mono text-[12px] tabular-nums text-ink">
                            {asset.updatedLabel || '—'}
                        </dd>
                    </dl>
                </div>
            )}

            {/* Used in Backlinks */}
            <section
                aria-label="Asset references"
                className={cn(variant === 'sidebar' ? 'space-y-2 p-4' : 'space-y-2')}
            >
                <div className="flex items-center justify-between text-[13px] font-medium text-ink">
                    <span>
                        {variant === 'slideout'
                            ? `Used in ${asset.backlinks.length} ${asset.backlinks.length === 1 ? 'entry' : 'entries'}`
                            : 'Used in'}
                    </span>
                    {variant === 'sidebar' && (
                        <span className="text-[12px] font-normal tabular-nums text-ink-muted">
                            {asset.backlinkCount}{' '}
                            {asset.backlinkCount === 1 ? 'entry' : 'entries'}
                        </span>
                    )}
                </div>

                {asset.backlinks.length === 0 ? (
                    <p className="text-[12px] text-ink-muted">
                        Not referenced by any entries, globals, or navigations.
                    </p>
                ) : (
                    <ul className="divide-y divide-border-row overflow-hidden rounded-md border border-border bg-surface">
                        {asset.backlinks.map((ref) => {
                            const Icon = backlinkIcon(ref.kind);
                            return (
                                <li
                                    key={`${ref.kind}-${ref.id}`}
                                    className="flex min-h-[36px] items-center justify-between gap-2 px-3 py-1.5 text-[12.5px]"
                                >
                                    <div className="flex min-w-0 items-center gap-2">
                                        <Icon
                                            className="h-3.5 w-3.5 shrink-0 text-ink-muted"
                                            strokeWidth={1.75}
                                            aria-hidden="true"
                                        />
                                        {ref.url ? (
                                            <Link
                                                href={ref.url}
                                                className="truncate font-medium text-ink underline decoration-border-strong underline-offset-2 transition-colors hover:decoration-signal-strong"
                                            >
                                                {ref.title}
                                            </Link>
                                        ) : (
                                            <span className="truncate font-medium text-ink">
                                                {ref.title}
                                            </span>
                                        )}
                                        <span className="shrink-0 text-[11.5px] text-ink-muted">
                                            {ref.contextLabel}
                                        </span>
                                    </div>
                                    <div className="flex shrink-0 items-center gap-1.5">
                                        {ref.status && (
                                            <StatusChip status={ref.status} size="sm" />
                                        )}
                                        {ref.url && (
                                            <ArrowUpRight
                                                className="h-3.5 w-3.5 text-ink-muted"
                                                strokeWidth={1.75}
                                                aria-hidden="true"
                                            />
                                        )}
                                    </div>
                                </li>
                            );
                        })}
                    </ul>
                )}
            </section>
        </div>
    );

    return (
        <div className="flex min-h-0 flex-1 flex-col">
            {bodyContent}

            {variant === 'sidebar' ? (
                <div className="flex shrink-0 items-center gap-2 border-t border-border bg-canvas px-4 py-3">
                    {canUpload && canEdit && onReplace && (
                        <Button
                            type="button"
                            variant="outline"
                            size="sm"
                            onClick={onReplace}
                            className="h-8 gap-1.5 px-2.5 text-[12.5px]"
                        >
                            <RefreshCw className="h-3.5 w-3.5" strokeWidth={1.75} />
                            <span>Replace</span>
                        </Button>
                    )}
                    <Button
                        asChild
                        variant="outline"
                        size="sm"
                        className="h-8 gap-1.5 px-2.5 text-[12.5px]"
                    >
                        <a href={asset.downloadUrl} download>
                            <Download className="h-3.5 w-3.5" strokeWidth={1.75} />
                            <span>Download</span>
                        </a>
                    </Button>
                    {canDelete && onRequestDelete && (
                        <Button
                            type="button"
                            variant="destructive-ghost"
                            size="sm"
                            onClick={() => onRequestDelete(asset)}
                            aria-label={`Delete ${asset.filename}`}
                            className="ml-auto h-8 gap-1 px-2 text-[12.5px]"
                        >
                            <Trash2 className="h-3.5 w-3.5" strokeWidth={1.75} />
                            <span>Delete</span>
                        </Button>
                    )}
                </div>
            ) : (
                <div className="flex shrink-0 items-center justify-end gap-2.5 border-t border-border bg-surface px-6 py-3.5">
                    {isDirty && (
                        <span className="mr-auto hidden items-center gap-1.5 text-xs text-ink-muted sm:inline-flex tabular-nums">
                            <span className="h-1.5 w-1.5 rounded-full bg-signal" aria-hidden="true" />
                            <span>
                                {dirtyCount} unsaved {dirtyCount === 1 ? 'change' : 'changes'}
                            </span>
                        </span>
                    )}
                    <Button
                        type="button"
                        variant="secondary"
                        disabled={saving}
                        onClick={onCancel}
                    >
                        Cancel
                    </Button>
                    {canEdit && (
                        <Button
                            type="button"
                            disabled={saving}
                            onClick={() => void submitSave()}
                        >
                            {saving ? 'Saving…' : 'Save'}
                        </Button>
                    )}
                </div>
            )}
        </div>
    );
}
