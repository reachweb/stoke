/**
 * Bulk AI Alt-Text Generation Confirmation Dialog (`R8.1` Wave 6 + `T10.5`, Paraframe `frame:dcogwqss4l`).
 *
 * Centered 480px dialog (`rounded-lg`, dimmed no-blur backdrop) dispatching a durable background
 * workflow staging alt-text proposals in AI / MCP Inbox without modifying `.meta/*.yaml` sidecars
 * until human approval. In zero-API-key mode (`aiAltTextEnabled={false}`), promotes a site-identified
 * MCP prompt copy action for local agents.
 */

import * as React from 'react';
import { Link, router } from '@inertiajs/react';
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
import { buildAltTextMcpPrompt } from '@/lib/mcpPrompts';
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
    brandName?: string;
    siteUrl?: string | null;
    aiAltTextEnabled?: boolean;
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
    modelTier = 'cheapest',
    brandName,
    siteUrl,
    aiAltTextEnabled = true,
    onStaged,
}: GenerateAltTextDialogProps) {
    const cleanPrefix = cpPrefix.replace(/\/+$/, '');
    const resolvedModelTier = modelTier?.trim() || 'cheapest';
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
        const prompt = buildAltTextMcpPrompt({
            brandName,
            siteUrl,
            folder: scope === 'missing' ? folder : undefined,
            assetPath: scope === 'selected' && selectedAsset ? selectedAsset.path : undefined,
            language,
        });
        const copied = await copyTextToClipboard(prompt);
        if (copied) {
            toast.success('Copied MCP prompt to clipboard.');
        } else {
            toast.error('Could not copy MCP prompt.');
        }
    };

    const handleStartWorkflow = async () => {
        if (!aiAltTextEnabled || submitting || targetCount === 0) return;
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
                workflowRunId?: string;
                alreadyRunning?: boolean;
                totalCount?: number;
                stagedCount?: number;
                failedCount?: number;
                stoppedReason?: string | null;
                status?: 'queued' | 'empty' | string;
                inboxUrl?: string;
                message?: string;
            };
            if (!resp.ok || !body.ok) {
                toast.error(body.message || `Could not start alt-text workflow (${resp.status}).`);
                return;
            }

            const resolvedInboxUrl = body.inboxUrl || `${cleanPrefix}/ai-inbox?tab=alt-text`;
            const action = {
                label: 'Review in Inbox',
                onClick: () => router.visit(resolvedInboxUrl),
            };

            // Durable background workflow response (`202 Accepted` or deduplicated `200 OK`)
            if (body.status === 'queued' || body.workflowRunId) {
                const queuedCount = body.totalCount ?? targetCount;
                onOpenChange(false);
                if (body.alreadyRunning) {
                    toast(
                        body.message ||
                            `A bulk alt-text batch for ${queuedCount} ${queuedCount === 1 ? 'image' : 'images'} is already running.`,
                        { action },
                    );
                } else {
                    toast.success(
                        body.message ||
                            `Queued alt-text generation for ${queuedCount} ${queuedCount === 1 ? 'image' : 'images'}. Proposals appear live in AI / MCP Inbox.`,
                        { action },
                    );
                }
                onStaged?.(queuedCount, resolvedInboxUrl);
                return;
            }

            if (body.status === 'empty') {
                onOpenChange(false);
                toast(body.message || 'No raster images missing alt text were found to stage.');
                onStaged?.(0, resolvedInboxUrl);
                return;
            }

            // Backwards-compatible synchronous staging response fallback
            const count = body.stagedCount ?? body.totalCount ?? 0;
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
            if (failed > 0) {
                toast.warning(
                    body.message ||
                        `Staged ${count} alt-text ${count === 1 ? 'proposal' : 'proposals'} (${failed} failed).`,
                    { action },
                );
            } else if (count === 0) {
                toast(body.message || 'No raster images missing alt text were found to stage.');
            } else {
                toast.success(
                    body.message ||
                        `Staged ${count} alt-text ${count === 1 ? 'proposal' : 'proposals'} in AI / MCP Inbox.`,
                    { action },
                );
            }
            onStaged?.(count, resolvedInboxUrl);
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
                        {scope === 'selected' ? (
                            <>
                                Generate alt text for the selected image in{' '}
                                <code className="font-mono text-[12px] text-ink">
                                    {folderLabel}
                                </code>
                                . The image is resized before analysis and staged in AI / MCP Inbox
                                for your review. Nothing is written to{' '}
                                <code className="font-mono text-[12px] text-ink">.meta/*.yaml</code>{' '}
                                until you approve.
                            </>
                        ) : (
                            <>
                                Scan {targetCount} {targetCount === 1 ? 'image' : 'images'} in{' '}
                                <code className="font-mono text-[12px] text-ink">
                                    {folderLabel}
                                </code>{' '}
                                that don&apos;t have alt text yet. Each image is resized before
                                analysis and staged in AI / MCP Inbox for your review. Nothing is
                                written to{' '}
                                <code className="font-mono text-[12px] text-ink">.meta/*.yaml</code>{' '}
                                until you approve.
                            </>
                        )}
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

                    {/* Neutral Info Strip (`frame:dcogwqss4l`) or Calm Zero-Key Guidance */}
                    {aiAltTextEnabled ? (
                        <div className="flex items-start gap-2 rounded-md border border-border bg-subtle px-3 py-2 text-[12px] leading-relaxed text-ink-secondary">
                            <Info
                                className="mt-0.5 h-3.5 w-3.5 shrink-0 text-ink-muted"
                                strokeWidth={1.75}
                                aria-hidden="true"
                            />
                            <span>
                                Tier: <span className="font-mono">{resolvedModelTier}</span> · Up to
                                50 images per workflow · Runs in background; proposals appear live
                                in AI / MCP Inbox
                            </span>
                        </div>
                    ) : (
                        <div
                            data-testid="alt-text-zero-key-notice"
                            className="flex items-start gap-2 rounded-md border border-border bg-subtle px-3 py-2.5 text-[12px] leading-relaxed text-ink-secondary"
                        >
                            <Info
                                className="mt-0.5 h-3.5 w-3.5 shrink-0 text-ink-muted"
                                strokeWidth={1.75}
                                aria-hidden="true"
                            />
                            <span>
                                Built-in AI isn&apos;t configured on this server. Copy the
                                site-identified MCP prompt below for your local agent, or configure
                                a provider in{' '}
                                <Link
                                    href={`${cleanPrefix}/settings/ai`}
                                    className="font-medium text-ink underline decoration-signal-strong underline-offset-2 transition-colors hover:decoration-signal"
                                >
                                    Settings → AI
                                </Link>
                                .
                            </span>
                        </div>
                    )}
                </div>

                <DialogFooter
                    className={cn(
                        'flex-row items-center gap-2 pt-2',
                        aiAltTextEnabled
                            ? 'justify-between sm:justify-between'
                            : 'justify-end sm:justify-end',
                    )}
                >
                    {aiAltTextEnabled ? (
                        <>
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
                                        <Loader2
                                            className="h-3.5 w-3.5 animate-spin"
                                            aria-hidden="true"
                                        />
                                    )}
                                    <span>{submitting ? 'Queuing…' : 'Start workflow'}</span>
                                </Button>
                            </div>
                        </>
                    ) : (
                        <>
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
                                variant="outline"
                                size="sm"
                                disabled
                                data-testid="start-alt-text-workflow-btn"
                            >
                                Start workflow
                            </Button>
                            <Button
                                type="button"
                                size="sm"
                                data-testid="copy-mcp-alt-prompt-btn"
                                onClick={() => void handleCopyMcpPrompt()}
                                className="gap-1.5"
                            >
                                <Copy className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />
                                <span>Copy MCP prompt</span>
                            </Button>
                        </>
                    )}
                </DialogFooter>
            </DialogContent>
        </Dialog>
    );
}
