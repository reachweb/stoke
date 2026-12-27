/**
 * Bulk AI Alt-Text Generation Confirmation Dialog (`R8.1` Wave 6, Paraframe `frame:dcogwqss4l`).
 *
 * Centered 480px dialog (`rounded-lg`, dimmed no-blur backdrop) staging alt-text proposals in
 * AI / MCP Inbox without modifying `.meta/*.yaml` sidecars until human approval.
 */

import * as React from 'react';
import { router } from '@inertiajs/react';
import { Copy, Info, Loader2 } from 'lucide-react';
import { AiIcon } from '@/components/icons/AiIcon';
import { toast } from 'sonner';
import { Button } from '@/components/ui/button';
import {
    Dialog,
    DialogContent,
    DialogDescription,
    DialogFooter,
    DialogHeader,
    DialogTitle,
} from '@/components/ui/dialog';
import { Label } from '@/components/ui/label';
import { NativeSelect } from '@/components/ui/NativeSelect';
import { copyTextToClipboard } from '@/lib/clipboard';
import { buildJsonHeaders, cpFetch } from '@/lib/csrf';
import { cn } from '@/lib/utils';
import type { SharedSite } from '@/types/inertia';
import type { AssetItemDto } from '@/types/media';

export interface GenerateAltTextDialogProps {
    open: boolean;
    onOpenChange: (open: boolean) => void;
    cpPrefix: string;
    folder: string;
    recursive?: boolean;
    missingAltCount: number;
    selectedAsset: AssetItemDto | null;
    sites: readonly SharedSite[];
    modelTier?: string;
    onStaged?: (stagedCount: number, inboxUrl?: string) => void;
}

export function GenerateAltTextDialog({
    open,
    onOpenChange,
    cpPrefix,
    folder,
    recursive = true,
    missingAltCount,
    selectedAsset,
    sites,
    onStaged,
}: GenerateAltTextDialogProps) {
    const cleanPrefix = cpPrefix.replace(/\/+$/, '');
    const canTargetSelected = Boolean(selectedAsset && selectedAsset.isRaster);
    const [scope, setScope] = React.useState<'missing' | 'selected'>(() =>
        missingAltCount > 0 ? 'missing' : 'selected',
    );
    const [language, setLanguage] = React.useState<string>(() => sites[0]?.locale || 'en');
    const [submitting, setSubmitting] = React.useState(false);

    const prevOpenRef = React.useRef(false);
    const abortRef = React.useRef<AbortController | null>(null);
    const mountedRef = React.useRef(true);

    React.useEffect(() => {
        mountedRef.current = true;
        return () => {
            mountedRef.current = false;
            abortRef.current?.abort();
        };
    }, []);

    // Reset form state ONLY on the `false -> true` open transition so prop reloads while open
    // never overwrite the user's chosen scope or language.
    React.useEffect(() => {
        if (open && !prevOpenRef.current) {
            setScope(missingAltCount > 0 ? 'missing' : canTargetSelected ? 'selected' : 'missing');
            setLanguage(sites[0]?.locale || 'en');
        }
        prevOpenRef.current = open;
    }, [canTargetSelected, missingAltCount, open, sites]);

    const languageOptions = React.useMemo(() => {
        const seen = new Set<string>();
        const opts: Array<{ locale: string; label: string }> = [];
        for (const site of sites) {
            const loc = site.locale || 'en';
            if (seen.has(loc)) continue;
            seen.add(loc);
            opts.push({ locale: loc, label: `${site.name} (${loc})` });
        }
        if (opts.length === 0) {
            opts.push({ locale: 'en', label: 'English (en)' });
        }
        return opts;
    }, [sites]);

    const folderLabel = folder || 'public/assets';
    const targetCount = scope === 'selected' ? (canTargetSelected ? 1 : 0) : missingAltCount;

    const handleCopyMcpPrompt = async () => {
        const prompt =
            scope === 'selected' && selectedAsset
                ? `Inspect the Stoke asset "${selectedAsset.path}" and write concise accessible alt text in locale "${language}" using update_asset_meta.`
                : `Find all raster images missing alt text in folder "${folderLabel}" via list_assets, generate concise accessible alt text in locale "${language}", and save each via update_asset_meta.`;
        const copied = await copyTextToClipboard(prompt);
        if (copied) {
            toast.success('Copied MCP prompt to clipboard.');
        } else {
            toast.error('Could not copy MCP prompt.');
        }
    };

    const handleStartWorkflow = async () => {
        if (submitting || targetCount === 0) return;
        abortRef.current?.abort();
        const controller = new AbortController();
        abortRef.current = controller;
        setSubmitting(true);
        try {
            const resp = await cpFetch(
                `${cleanPrefix}/api/ai/assets/alt-text/bulk`,
                {
                    method: 'POST',
                    credentials: 'same-origin',
                    headers: buildJsonHeaders(),
                    signal: controller.signal,
                    body: JSON.stringify({
                        folder,
                        scope,
                        paths: scope === 'selected' && selectedAsset ? [selectedAsset.path] : [],
                        language,
                        ...(scope === 'missing' ? { recursive } : {}),
                    }),
                },
                { cpPrefix: cleanPrefix },
            );
            if (!mountedRef.current) return;

            const body = (await resp.json().catch(() => ({}))) as {
                ok?: boolean;
                stagedCount?: number;
                failedCount?: number;
                stoppedReason?: string | null;
                inboxUrl?: string;
                message?: string;
            };
            if (!resp.ok || !body.ok) {
                toast.error(body.message || `Could not start alt-text workflow (${resp.status}).`);
                return;
            }
            const count = body.stagedCount ?? 0;
            const failed = body.failedCount ?? 0;
            if (count === 0 && failed > 0) {
                toast.error(
                    body.stoppedReason ||
                        body.message ||
                        `Could not generate alt text for ${failed} image(s).`,
                );
                return;
            }

            onOpenChange(false);
            const action = body.inboxUrl
                ? {
                      label: 'Review in Inbox',
                      onClick: () => router.visit(body.inboxUrl!),
                  }
                : undefined;

            if (failed > 0) {
                toast.warning(
                    body.message ||
                        `Staged ${count} alt-text ${count === 1 ? 'proposal' : 'proposals'} (${failed} failed).`,
                    action ? { action } : undefined,
                );
            } else if (count === 0) {
                toast(
                    body.message || 'No raster images missing alt text were found to stage.',
                );
            } else {
                toast.success(
                    body.message ||
                        `Staged ${count} alt-text ${count === 1 ? 'proposal' : 'proposals'} in AI / MCP Inbox.`,
                    action ? { action } : undefined,
                );
            }
            onStaged?.(count, body.inboxUrl);
        } catch (err) {
            if (err instanceof DOMException && err.name === 'AbortError') return;
            if (mountedRef.current) {
                toast.error('Network error while starting alt-text workflow.');
            }
        } finally {
            if (abortRef.current === controller) {
                abortRef.current = null;
                if (mountedRef.current) {
                    setSubmitting(false);
                }
            }
        }
    };

    return (
        <Dialog open={open} onOpenChange={(next) => !submitting && onOpenChange(next)}>
            <DialogContent
                data-testid="generate-alt-text-dialog"
                className="max-w-[480px] rounded-lg border-border bg-surface p-6"
            >
                <DialogHeader className="space-y-2">
                    <div className="flex items-center gap-2">
                        <AiIcon
                            className="h-4 w-4 shrink-0 text-ai"
                            strokeWidth={1.75}
                            aria-hidden="true"
                        />
                        <DialogTitle className="text-[16px] font-semibold text-ink">
                            Generate missing alt text
                        </DialogTitle>
                    </div>
                    <DialogDescription className="text-[13px] leading-relaxed text-ink-secondary">
                        Scan {targetCount} {targetCount === 1 ? 'image' : 'images'} in{' '}
                        <code className="font-mono text-[12px] text-ink">{folderLabel}</code> that
                        don&apos;t have alt text yet. Each image is resized before analysis and
                        staged in AI / MCP Inbox for your review. Nothing is written to{' '}
                        <code className="font-mono text-[12px] text-ink">.meta/*.yaml</code> until
                        you approve.
                    </DialogDescription>
                </DialogHeader>

                <div className="space-y-4 py-1">
                    {/* Radio Scope (`frame:dcogwqss4l` — visible focus ring + high-contrast ink dot on coral) */}
                    <fieldset className="space-y-2">
                        <legend className="text-[12.5px] font-medium text-ink">Scope</legend>
                        <div className="divide-y divide-border overflow-hidden rounded-md border border-border bg-surface">
                            <label
                                className={cn(
                                    'flex cursor-pointer items-center gap-2.5 px-3 py-2.5 text-[13px] transition-colors focus-within:outline-2 focus-within:outline-offset-[-2px] focus-within:outline-border-focus',
                                    scope === 'missing'
                                        ? 'bg-surface font-medium text-ink'
                                        : 'text-ink-secondary hover:bg-subtle/50',
                                )}
                            >
                                <input
                                    type="radio"
                                    name="alt-text-scope"
                                    value="missing"
                                    checked={scope === 'missing'}
                                    onChange={() => setScope('missing')}
                                    className="sr-only"
                                />
                                <span
                                    aria-hidden="true"
                                    className={cn(
                                        'grid h-4 w-4 shrink-0 place-items-center rounded-full border',
                                        scope === 'missing'
                                            ? 'border-signal bg-signal'
                                            : 'border-border-strong bg-surface',
                                    )}
                                >
                                    {scope === 'missing' && (
                                        <span className="h-1.5 w-1.5 rounded-full bg-on-signal" />
                                    )}
                                </span>
                                <span>Missing alt only ({missingAltCount})</span>
                            </label>

                            <label
                                className={cn(
                                    'flex items-center gap-2.5 px-3 py-2.5 text-[13px] transition-colors focus-within:outline-2 focus-within:outline-offset-[-2px] focus-within:outline-border-focus',
                                    canTargetSelected
                                        ? 'cursor-pointer'
                                        : 'cursor-not-allowed opacity-50',
                                    scope === 'selected'
                                        ? 'bg-surface font-medium text-ink'
                                        : 'text-ink-secondary hover:bg-subtle/50',
                                )}
                            >
                                <input
                                    type="radio"
                                    name="alt-text-scope"
                                    value="selected"
                                    disabled={!canTargetSelected}
                                    checked={scope === 'selected'}
                                    onChange={() => setScope('selected')}
                                    className="sr-only"
                                />
                                <span
                                    aria-hidden="true"
                                    className={cn(
                                        'grid h-4 w-4 shrink-0 place-items-center rounded-full border',
                                        scope === 'selected'
                                            ? 'border-signal bg-signal'
                                            : 'border-border-strong bg-surface',
                                    )}
                                >
                                    {scope === 'selected' && (
                                        <span className="h-1.5 w-1.5 rounded-full bg-on-signal" />
                                    )}
                                </span>
                                <span>Selected assets ({canTargetSelected ? 1 : 0})</span>
                            </label>
                        </div>
                    </fieldset>

                    {/* Language Select */}
                    <div className="space-y-1.5">
                        <Label htmlFor="alt-text-language" className="text-[12.5px] font-medium">
                            Language
                        </Label>
                        <NativeSelect
                            id="alt-text-language"
                            value={language}
                            onChange={(e) => setLanguage(e.target.value)}
                            className="font-normal cursor-pointer"
                        >
                            {languageOptions.map((opt) => (
                                <option key={opt.locale} value={opt.locale}>
                                    {opt.label}
                                </option>
                            ))}
                        </NativeSelect>
                    </div>

                    {/* Neutral Info Strip (`frame:dcogwqss4l`) */}
                    <div className="flex items-center gap-2 rounded-md border border-border bg-subtle px-3 py-2 text-[12px] text-ink-secondary">
                        <Info
                            className="h-3.5 w-3.5 shrink-0 text-ink-muted"
                            strokeWidth={1.75}
                            aria-hidden="true"
                        />
                        <span>
                            Tier: <span className="font-mono">cheapest</span> ·
                            Up to 10 images per batch · Results appear live in AI / MCP Inbox
                        </span>
                    </div>
                </div>

                <DialogFooter className="flex-row items-center justify-between gap-2 pt-2 sm:justify-between">
                    <button
                        type="button"
                        data-testid="copy-mcp-alt-prompt-btn"
                        onClick={() => void handleCopyMcpPrompt()}
                        className="inline-flex items-center gap-1.5 text-[12px] font-medium text-ink-secondary underline decoration-border-strong underline-offset-4 transition-colors hover:text-ink cursor-pointer"
                    >
                        <Copy className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />
                        <span>Copy MCP prompt instead</span>
                    </button>

                    <div className="flex items-center gap-2">
                        <Button
                            type="button"
                            variant="outline"
                            size="sm"
                            disabled={submitting}
                            onClick={() => onOpenChange(false)}
                        >
                            Cancel
                        </Button>
                        <Button
                            type="button"
                            size="sm"
                            disabled={submitting || targetCount === 0}
                            data-testid="start-alt-text-workflow-btn"
                            onClick={() => void handleStartWorkflow()}
                            className="gap-1.5"
                        >
                            {submitting && (
                                <Loader2 className="h-3.5 w-3.5 animate-spin" aria-hidden="true" />
                            )}
                            <span>{submitting ? 'Staging…' : 'Start workflow'}</span>
                        </Button>
                    </div>
                </DialogFooter>
            </DialogContent>
        </Dialog>
    );
}
