/**
 * AI Image Generation 480px Right-Edge Slideout (`R8.1` Wave 6, Paraframe `frame:37uxvq40fm`).
 *
 * Mounted inside `SlideoutDrawer.tsx` (`widthClass: 'max-w-[480px]'`, `hideDefaultHeader: true`):
 * - Prompt textarea, roving-tabindex Aspect ratio segmented control, accessible `NativeSelect`
 *   for Quality & Destination folder, raster-only Reference image picker (`MediaPickerModal`
 *   wired to `cpPrefix`), live preview via CP asset file route, `canEditMeta`-gated Alt text &
 *   Credit fields, `AbortController` cleanup, and sticky Regenerate / Done footer.
 */

import * as React from 'react';
import {
    ChevronRight,
    Folder,
    ImagePlus,
    Loader2,
    RectangleHorizontal,
    RectangleVertical,
    RefreshCw,
    Square,
    X,
} from 'lucide-react';
import { AiIcon } from '@/components/icons/AiIcon';
import { toast } from 'sonner';
import { MediaPickerModal } from '@/components/media/MediaPickerModal';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { NativeSelect } from '@/components/ui/NativeSelect';
import { Textarea } from '@/components/ui/textarea';
import { deleteAssetByPath, updateAssetMeta } from '@/lib/assetApi';
import { buildJsonHeaders, cpFetch } from '@/lib/csrf';
import { cn } from '@/lib/utils';
import type { GenerateImageResponse } from '@/types/ai';
import type { AssetFolderNode, AssetItemDto } from '@/types/media';

export interface GenerateImageSlideoutProps {
    cpPrefix: string;
    defaultFolder: string;
    folders: readonly AssetFolderNode[];
    canEditMeta: boolean;
    canDelete?: boolean;
    /** Notifies parent `SlideoutDrawer` of dirty state for Escape/scrim unsaved-changes guard. */
    onDirtyChange?: (isDirty: boolean, count?: number) => void;
    /** Registers async save handler with parent `SlideoutDrawer` ("Save & Close"). */
    onRegisterSaveHandler?: (fn: (() => Promise<boolean>) | undefined) => void;
    onGeneratedSaved: (path: string) => void;
    onClose: () => void;
    /** Closes the slideout immediately after a successful save (bypassing dirty prompt). */
    onForceClose?: () => void;
}

type AspectRatioOption = 'landscape' | 'square' | 'portrait';
type QualityOption = 'high' | 'medium' | 'low';

const ASPECT_OPTIONS: ReadonlyArray<{
    value: AspectRatioOption;
    label: string;
    icon: typeof Square;
}> = [
    { value: 'landscape', label: 'Landscape 16:9', icon: RectangleHorizontal },
    { value: 'square', label: 'Square 1:1', icon: Square },
    { value: 'portrait', label: 'Portrait 4:5', icon: RectangleVertical },
];

function flattenFolderPaths(nodes: readonly AssetFolderNode[]): string[] {
    const out: string[] = [];
    const walk = (items: readonly AssetFolderNode[]) => {
        for (const node of items) {
            out.push(node.path);
            if (node.children.length > 0) walk(node.children);
        }
    };
    walk(nodes);
    return out;
}

function resolveCpPreviewUrl(cleanPrefix: string, result: GenerateImageResponse): string {
    if (
        result.url &&
        (result.url.startsWith(`${cleanPrefix}/assets/file/`) ||
            result.url.startsWith('/img/') ||
            result.url.startsWith('http://') ||
            result.url.startsWith('https://'))
    ) {
        return result.url;
    }
    const encoded = result.path
        .replace(/^\/+/, '')
        .split('/')
        .map((seg) => encodeURIComponent(seg))
        .join('/');
    return `${cleanPrefix}/assets/file/${encoded}`;
}

export function GenerateImageSlideout({
    cpPrefix,
    defaultFolder,
    folders,
    canEditMeta,
    canDelete = false,
    onDirtyChange,
    onRegisterSaveHandler,
    onGeneratedSaved,
    onClose,
    onForceClose,
}: GenerateImageSlideoutProps) {
    const cleanPrefix = cpPrefix.replace(/\/+$/, '');
    const [prompt, setPrompt] = React.useState('');
    const [aspectRatio, setAspectRatio] = React.useState<AspectRatioOption>('landscape');
    const [quality, setQuality] = React.useState<QualityOption>('high');
    const [folder, setFolder] = React.useState<string>(() => defaultFolder || 'generated');
    const [referenceAsset, setReferenceAsset] = React.useState<AssetItemDto | null>(null);
    const [pickerOpen, setPickerOpen] = React.useState(false);

    const [generating, setGenerating] = React.useState(false);
    const [saving, setSaving] = React.useState(false);
    const [result, setResult] = React.useState<GenerateImageResponse | null>(null);
    const [altText, setAltText] = React.useState('');
    const [credit, setCredit] = React.useState('AI generated');
    const [errorMessage, setErrorMessage] = React.useState<string | null>(null);

    const abortRef = React.useRef<AbortController | null>(null);
    const mountedRef = React.useRef(true);
    const savedNotifiedRef = React.useRef(false);
    const resultRef = React.useRef<GenerateImageResponse | null>(result);
    resultRef.current = result;
    const onGeneratedSavedRef = React.useRef(onGeneratedSaved);
    onGeneratedSavedRef.current = onGeneratedSaved;
    const onDirtyChangeRef = React.useRef(onDirtyChange);
    onDirtyChangeRef.current = onDirtyChange;
    const onRegisterSaveHandlerRef = React.useRef(onRegisterSaveHandler);
    onRegisterSaveHandlerRef.current = onRegisterSaveHandler;
    const radioRefs = React.useRef<Array<HTMLButtonElement | null>>([]);

    React.useEffect(() => {
        mountedRef.current = true;
        return () => {
            mountedRef.current = false;
            abortRef.current?.abort();
            // If an image was already persisted on disk before dismissing (e.g. Escape/scrim),
            // notify the Assets page on unmount so the grid stays in sync.
            if (resultRef.current && !savedNotifiedRef.current) {
                savedNotifiedRef.current = true;
                onGeneratedSavedRef.current(resultRef.current.path);
            }
        };
    }, []);

    const isDirty =
        generating ||
        saving ||
        Boolean(result && canEditMeta && (altText !== result.alt || credit !== result.credit));

    React.useEffect(() => {
        onDirtyChangeRef.current?.(isDirty, isDirty ? 1 : 0);
    }, [isDirty]);

    const folderOptions = React.useMemo(() => {
        const set = new Set<string>(flattenFolderPaths(folders));
        if (defaultFolder) set.add(defaultFolder);
        set.add('generated');
        return Array.from(set).sort();
    }, [defaultFolder, folders]);

    const handleClose = () => {
        if (generating || saving) return;
        onClose();
    };

    const handleGenerate = async () => {
        const trimmed = prompt.trim();
        if (!trimmed || generating) {
            if (!trimmed) setErrorMessage('Enter a prompt describing the image.');
            return;
        }

        const previousPath = result?.path ?? null;
        abortRef.current?.abort();
        const controller = new AbortController();
        abortRef.current = controller;

        setGenerating(true);
        setErrorMessage(null);
        try {
            const resp = await cpFetch(
                `${cleanPrefix}/api/ai/assets/generate`,
                {
                    method: 'POST',
                    credentials: 'same-origin',
                    headers: buildJsonHeaders(),
                    signal: controller.signal,
                    body: JSON.stringify({
                        prompt: trimmed,
                        size: aspectRatio,
                        quality,
                        folder: folder || 'generated',
                        referencePath: referenceAsset?.path ?? undefined,
                    }),
                },
                { cpPrefix: cleanPrefix },
            );
            if (!mountedRef.current) return;

            const body = (await resp.json().catch(() => ({}))) as Partial<GenerateImageResponse>;
            if (!resp.ok || !body.ok || !body.path || !body.url) {
                const msg = body.message || `Image generation failed (${resp.status}).`;
                setErrorMessage(msg);
                toast.error(msg);
                return;
            }
            const full = body as GenerateImageResponse;
            setResult(full);
            setAltText(full.alt || trimmed.slice(0, 125));
            setCredit(full.credit || 'AI generated');
            savedNotifiedRef.current = false;
            toast.success('Generated image saved to library. Review alt text or regenerate.');

            // Clean up superseded preview on Regenerate when caller holds delete permission.
            if (previousPath && previousPath !== full.path && canDelete) {
                void deleteAssetByPath({
                    path: previousPath,
                    force: false,
                    deleteUrl: `${cleanPrefix}/assets`,
                }).catch(() => {});
            }
        } catch (err) {
            if (err instanceof DOMException && err.name === 'AbortError') return;
            if (!mountedRef.current) return;
            const msg = 'Network error while generating image.';
            setErrorMessage(msg);
            toast.error(msg);
        } finally {
            if (abortRef.current === controller) {
                abortRef.current = null;
                if (mountedRef.current) {
                    setGenerating(false);
                }
            }
        }
    };

    const saveToLibrary = React.useCallback(async (): Promise<boolean> => {
        if (!result || generating || saving) return false;
        setSaving(true);
        try {
            if (canEditMeta && (altText !== result.alt || credit !== result.credit)) {
                await updateAssetMeta({
                    path: result.path,
                    alt: altText,
                    credit,
                    metaUrl: `${cleanPrefix}/assets/meta`,
                });
            }
            if (!mountedRef.current) return false;
            setResult((prev) => (prev ? { ...prev, alt: altText, credit } : prev));
            savedNotifiedRef.current = true;
            onDirtyChangeRef.current?.(false, 0);
            toast.success(`Saved "${result.path}" to asset library.`);
            onGeneratedSavedRef.current(result.path);
            return true;
        } catch (err) {
            if (mountedRef.current) {
                toast.error(err instanceof Error ? err.message : 'Failed to save asset metadata.');
            }
            return false;
        } finally {
            if (mountedRef.current) {
                setSaving(false);
            }
        }
    }, [altText, canEditMeta, cleanPrefix, credit, generating, result, saving]);

    React.useEffect(() => {
        onRegisterSaveHandlerRef.current?.(result && !generating ? saveToLibrary : undefined);
        return () => {
            onRegisterSaveHandlerRef.current?.(undefined);
        };
    }, [generating, result, saveToLibrary]);

    const handleSaveToLibrary = async () => {
        const saved = await saveToLibrary();
        if (saved && mountedRef.current) {
            if (onForceClose) {
                onForceClose();
            } else {
                onClose();
            }
        }
    };

    const handleAspectKeyDown = (e: React.KeyboardEvent<HTMLButtonElement>, index: number) => {
        if (e.key !== 'ArrowRight' && e.key !== 'ArrowLeft' && e.key !== 'ArrowDown' && e.key !== 'ArrowUp') {
            return;
        }
        e.preventDefault();
        const delta = e.key === 'ArrowRight' || e.key === 'ArrowDown' ? 1 : -1;
        const nextIdx = (index + delta + ASPECT_OPTIONS.length) % ASPECT_OPTIONS.length;
        setAspectRatio(ASPECT_OPTIONS[nextIdx].value);
        radioRefs.current[nextIdx]?.focus();
    };

    const dimensionsLabel =
        result?.width && result?.height ? `${result.width} × ${result.height}` : null;
    const previewSrc = result ? resolveCpPreviewUrl(cleanPrefix, result) : null;

    return (
        <div
            data-testid="generate-image-slideout"
            className="flex h-full min-h-0 flex-1 flex-col bg-surface text-ink"
        >
            {/* Header (`frame:37uxvq40fm`) */}
            <header className="flex h-[52px] shrink-0 items-center justify-between gap-2 border-b border-border px-5">
                <div className="flex items-center gap-2">
                    <AiIcon className="h-4 w-4 text-ai" strokeWidth={1.75} aria-hidden="true" />
                    <h2 className="text-[15px] font-semibold text-ink">Generate image</h2>
                </div>
                <button
                    type="button"
                    disabled={generating || saving}
                    aria-label="Close generate image slideout"
                    onClick={handleClose}
                    className="inline-flex h-7 w-7 items-center justify-center rounded-sm text-ink-muted transition-colors hover:bg-subtle hover:text-ink disabled:cursor-not-allowed disabled:opacity-45 cursor-pointer"
                >
                    <X className="h-4 w-4" strokeWidth={1.75} aria-hidden="true" />
                </button>
            </header>

            {/* Compact Form Body fitting cleanly in 900px (`frame:37uxvq40fm`) */}
            <div className="flex-1 space-y-3.5 overflow-y-auto px-5 py-4">
                <div className="space-y-1.5">
                    <Label htmlFor="gen-image-prompt" className="text-[13px] font-medium">
                        Prompt
                    </Label>
                    <Textarea
                        id="gen-image-prompt"
                        data-testid="gen-image-prompt"
                        rows={3}
                        value={prompt}
                        onChange={(e) => {
                            setPrompt(e.target.value);
                            setErrorMessage(null);
                        }}
                        placeholder="Describe the editorial illustration or photograph to generate…"
                        className="resize-none text-[13px] leading-relaxed"
                    />
                </div>

                {/* Aspect Ratio Segmented Control (`frame:37uxvq40fm` — roving tabindex + coral active) */}
                <div className="space-y-1.5">
                    <Label className="text-[13px] font-medium">Aspect ratio</Label>
                    <div
                        role="radiogroup"
                        aria-label="Aspect ratio"
                        className="grid grid-cols-3 gap-2"
                    >
                        {ASPECT_OPTIONS.map((opt, idx) => {
                            const Icon = opt.icon;
                            const active = aspectRatio === opt.value;
                            return (
                                <button
                                    key={opt.value}
                                    ref={(el) => {
                                        radioRefs.current[idx] = el;
                                    }}
                                    type="button"
                                    role="radio"
                                    tabIndex={active ? 0 : -1}
                                    aria-checked={active}
                                    data-testid={`aspect-ratio-${opt.value}`}
                                    onClick={() => setAspectRatio(opt.value)}
                                    onKeyDown={(e) => handleAspectKeyDown(e, idx)}
                                    className={cn(
                                        'inline-flex h-9 items-center justify-center gap-1.5 rounded-md border px-2 text-[12px] transition-colors cursor-pointer',
                                        active
                                            ? 'border-signal-strong bg-row-selected font-medium text-ink'
                                            : 'border-border bg-surface text-ink-secondary hover:border-border-strong hover:text-ink',
                                    )}
                                >
                                    <Icon
                                        className={cn(
                                            'h-3.5 w-3.5 shrink-0',
                                            active ? 'text-signal-strong' : 'text-ink-muted',
                                        )}
                                        strokeWidth={1.75}
                                        aria-hidden="true"
                                    />
                                    <span className="truncate">{opt.label}</span>
                                </button>
                            );
                        })}
                    </div>
                </div>

                {/* Side-by-side Quality & Destination folder */}
                <div className="grid grid-cols-2 gap-3">
                    <div className="space-y-1.5">
                        <Label htmlFor="gen-image-quality" className="text-[13px] font-medium">
                            Quality
                        </Label>
                        <NativeSelect
                            id="gen-image-quality"
                            value={quality}
                            onChange={(e) => setQuality(e.target.value as QualityOption)}
                            className="font-normal cursor-pointer"
                        >
                            <option value="high">High</option>
                            <option value="medium">Medium</option>
                            <option value="low">Low</option>
                        </NativeSelect>
                    </div>

                    <div className="space-y-1.5">
                        <Label htmlFor="gen-image-folder" className="text-[13px] font-medium">
                            Destination folder
                        </Label>
                        <div className="relative">
                            <Folder
                                className="pointer-events-none absolute left-2.5 top-1/2 z-10 h-3.5 w-3.5 -translate-y-1/2 text-ink-muted"
                                strokeWidth={1.75}
                                aria-hidden="true"
                            />
                            <NativeSelect
                                id="gen-image-folder"
                                value={folder}
                                onChange={(e) => setFolder(e.target.value)}
                                className="pl-8 font-mono text-[12.5px] font-normal cursor-pointer"
                            >
                                {folderOptions.map((f) => (
                                    <option key={f} value={f}>
                                        {f}
                                    </option>
                                ))}
                            </NativeSelect>
                        </div>
                    </div>
                </div>

                {/* Optional Reference Image Picker Slot (`frame:37uxvq40fm`) */}
                <div className="space-y-1.5">
                    <div className="flex items-center justify-between">
                        <Label className="text-[13px] font-medium">Reference image</Label>
                        <span className="text-[11.5px] text-ink-muted">Optional (raster)</span>
                    </div>
                    {referenceAsset ? (
                        <div className="flex h-9 items-center justify-between gap-2 rounded-md border border-border bg-subtle/50 px-2.5 text-[12.5px]">
                            <div className="flex min-w-0 items-center gap-2">
                                {referenceAsset.thumbUrl && (
                                    <img
                                        src={referenceAsset.thumbUrl}
                                        alt=""
                                        className="h-6 w-6 rounded-sm object-cover"
                                    />
                                )}
                                <span className="truncate font-mono text-[12px] text-ink">
                                    {referenceAsset.path}
                                </span>
                            </div>
                            <button
                                type="button"
                                aria-label="Remove reference image"
                                onClick={() => setReferenceAsset(null)}
                                className="inline-flex h-6 w-6 items-center justify-center rounded-sm text-ink-muted hover:bg-subtle hover:text-ink cursor-pointer"
                            >
                                <X className="h-3.5 w-3.5" />
                            </button>
                        </div>
                    ) : (
                        <button
                            type="button"
                            data-testid="gen-image-reference-btn"
                            onClick={() => setPickerOpen(true)}
                            className="flex h-9 w-full items-center justify-between gap-2 rounded-md border border-border bg-surface px-3 text-[12.5px] text-ink-muted transition-colors hover:border-border-strong hover:text-ink cursor-pointer"
                        >
                            <span className="inline-flex items-center gap-2">
                                <ImagePlus className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />
                                <span>Choose from Assets</span>
                            </span>
                            <ChevronRight className="h-3.5 w-3.5" aria-hidden="true" />
                        </button>
                    )}
                </div>

                {errorMessage && (
                    <p role="alert" className="text-xs text-danger">
                        {errorMessage}
                    </p>
                )}

                {/* Preview Frame (`frame:37uxvq40fm`) */}
                <div className="space-y-1.5">
                    <div className="flex items-center justify-between">
                        <span className="text-[13px] font-medium text-ink">Preview</span>
                        {dimensionsLabel && (
                            <span className="font-mono text-[11.5px] text-ink-muted tabular-nums">
                                {dimensionsLabel}
                            </span>
                        )}
                    </div>

                    <div className="relative aspect-[16/9] w-full overflow-hidden rounded-md border border-border bg-subtle">
                        {generating ? (
                            <div className="flex h-full w-full flex-col items-center justify-center gap-2 text-xs text-ink-muted">
                                <Loader2 className="h-5 w-5 animate-spin text-ai" aria-hidden="true" />
                                <span>Generating image…</span>
                            </div>
                        ) : result && previewSrc ? (
                            <img
                                src={previewSrc}
                                alt={altText || result.alt}
                                data-testid="gen-image-preview"
                                className="h-full w-full object-contain"
                            />
                        ) : (
                            <div className="flex h-full w-full flex-col items-center justify-center gap-1.5 px-4 text-center text-xs text-ink-muted">
                                <AiIcon className="h-4 w-4 text-ai" strokeWidth={1.75} aria-hidden="true" />
                                <span>Preview appears here after generation.</span>
                            </div>
                        )}
                    </div>
                </div>

                {/* Editable Alt Text & Credit (`frame:37uxvq40fm`) */}
                {result && (
                    <div className="space-y-2">
                        {!canEditMeta && (
                            <p className="text-[11.5px] text-ink-muted">
                                Saved to <code className="font-mono">{result.path}</code>. Editing
                                alt text or credit requires <code className="font-mono">assets.edit</code>.
                            </p>
                        )}
                        <div className="grid grid-cols-[minmax(0,1fr)_136px] gap-3">
                            <div className="space-y-1">
                                <div className="flex items-center justify-between">
                                    <Label htmlFor="gen-image-alt" className="text-[12.5px] font-medium">
                                        Alt text
                                    </Label>
                                    <span className="font-mono text-[11px] text-ink-muted tabular-nums">
                                        {altText.length} / 160
                                    </span>
                                </div>
                                <Textarea
                                    id="gen-image-alt"
                                    data-testid="gen-image-alt-input"
                                    rows={2}
                                    disabled={!canEditMeta || saving}
                                    value={altText}
                                    onChange={(e) => setAltText(e.target.value)}
                                    className="resize-none text-[12.5px]"
                                />
                            </div>

                            <div className="space-y-1">
                                <Label htmlFor="gen-image-credit" className="text-[12.5px] font-medium">
                                    Credit
                                </Label>
                                <Input
                                    id="gen-image-credit"
                                    data-testid="gen-image-credit-input"
                                    disabled={!canEditMeta || saving}
                                    value={credit}
                                    onChange={(e) => setCredit(e.target.value)}
                                    className="h-9 text-[12.5px]"
                                />
                            </div>
                        </div>
                    </div>
                )}
            </div>

            {/* Sticky Footer (`frame:37uxvq40fm`) */}
            <footer className="flex shrink-0 items-center justify-end gap-2 border-t border-border bg-surface px-5 py-3.5">
                {result ? (
                    <>
                        <Button
                            type="button"
                            variant="outline"
                            size="sm"
                            disabled={generating || saving}
                            data-testid="gen-image-regenerate-btn"
                            onClick={() => void handleGenerate()}
                            className="gap-1.5"
                        >
                            <RefreshCw className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />
                            <span>Regenerate</span>
                        </Button>
                        <Button
                            type="button"
                            size="sm"
                            disabled={generating || saving}
                            data-testid="gen-image-save-btn"
                            onClick={() => void handleSaveToLibrary()}
                        >
                            {saving ? 'Saving…' : 'Save to library'}
                        </Button>
                    </>
                ) : (
                    <>
                        <Button
                            type="button"
                            variant="outline"
                            size="sm"
                            disabled={generating}
                            onClick={handleClose}
                        >
                            Cancel
                        </Button>
                        <Button
                            type="button"
                            size="sm"
                            disabled={generating || !prompt.trim()}
                            data-testid="gen-image-submit-btn"
                            onClick={() => void handleGenerate()}
                            className="gap-1.5"
                        >
                            {generating ? (
                                <Loader2 className="h-3.5 w-3.5 animate-spin" aria-hidden="true" />
                            ) : (
                                <AiIcon className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />
                            )}
                            <span>{generating ? 'Generating…' : 'Generate image'}</span>
                        </Button>
                    </>
                )}
            </footer>

            {/* Optional Reference Asset Picker Modal (wired to `cpPrefix`, raster-only validation) */}
            <MediaPickerModal
                open={pickerOpen}
                onOpenChange={setPickerOpen}
                mode="single"
                acceptMime="image/jpeg,image/png,image/webp,image/gif"
                assetsUrl={`${cleanPrefix}/assets`}
                uploadUrl={`${cleanPrefix}/assets/upload`}
                metaUrl={`${cleanPrefix}/assets/meta`}
                title="Choose reference image"
                onSelect={(selected) => {
                    const picked = selected[0];
                    if (picked && !picked.isRaster) {
                        toast.error(
                            'SVG and vector assets cannot be used as AI image generation references. Choose a PNG, JPG, or WebP.',
                        );
                        return false;
                    }
                    if (picked) setReferenceAsset(picked);
                }}
            />
        </div>
    );
}
