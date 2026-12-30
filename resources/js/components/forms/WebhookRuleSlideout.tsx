import * as React from 'react';
import { ArrowLeft, Loader2, X } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Switch } from '@/components/ui/switch';
import type { FormWebhookRuleDto } from '@/types/forms';

export interface WebhookRuleSlideoutProps {
    open: boolean;
    rule: FormWebhookRuleDto | null;
    isNew: boolean;
    onClose: () => void;
    onSave: (rule: FormWebhookRuleDto) => void;
    onTest?: (rule: FormWebhookRuleDto) => Promise<void>;
    readOnly?: boolean;
}

export function WebhookRuleSlideout({
    open,
    rule,
    isNew,
    onClose,
    onSave,
    onTest,
    readOnly = false,
}: WebhookRuleSlideoutProps) {
    const [draft, setDraft] = React.useState<FormWebhookRuleDto | null>(rule);
    const [testing, setTesting] = React.useState(false);

    React.useEffect(() => {
        if (open && rule) {
            setDraft({ ...rule });
        }
    }, [open, rule]);

    if (!open || !draft) return null;

    const patch = (p: Partial<FormWebhookRuleDto>) =>
        setDraft((prev) => (prev ? { ...prev, ...p } : prev));

    const buildFinal = (): FormWebhookRuleDto => ({
        ...draft,
        name: draft.name.trim() || 'Form webhook',
        url: draft.url.trim(),
        secret_env: draft.secret_env?.trim() || null,
        timeout_ms: Math.min(30000, Math.max(500, Number(draft.timeout_ms ?? 10000))),
    });

    const handleSubmit = (e: React.FormEvent) => {
        e.preventDefault();
        onSave(buildFinal());
    };

    return (
        <div
            className="fixed inset-0 z-50 flex justify-end bg-black/35"
            onClick={onClose}
            role="dialog"
            aria-modal="true"
            aria-label={isNew ? 'Add webhook' : 'Edit webhook'}
        >
            <form
                onSubmit={handleSubmit}
                onClick={(e) => e.stopPropagation()}
                className="flex h-full w-full max-w-[560px] flex-col rounded-l-xl border-l border-border bg-surface shadow-2xl"
            >
                <div className="shrink-0 border-b border-border px-5 pt-4 pb-3.5">
                    <div className="flex items-center justify-between">
                        <span className="inline-flex items-center gap-1 rounded bg-subtle px-2 py-0.5 text-[11px] font-medium text-ink-muted">
                            <ArrowLeft className="h-3 w-3" aria-hidden="true" />
                            Opened from: Connect
                        </span>
                        <button
                            type="button"
                            onClick={onClose}
                            aria-label="Close slideout"
                            className="rounded p-1 text-ink-muted hover:bg-interactive-hover hover:text-ink"
                        >
                            <X className="h-4 w-4" />
                        </button>
                    </div>
                    <h2 className="mt-2 text-[17px] font-semibold text-ink">
                        {isNew ? 'Add webhook' : 'Edit webhook'}
                    </h2>
                </div>

                <div className="flex-1 space-y-4 overflow-y-auto px-5 py-4">
                    <div className="flex items-end gap-4">
                        <div className="flex-1 space-y-1.5">
                            <Label htmlFor="webhook-name">Name</Label>
                            <Input
                                id="webhook-name"
                                disabled={readOnly}
                                value={draft.name}
                                onChange={(e) => patch({ name: e.target.value })}
                                placeholder="CRM Webhook"
                            />
                        </div>
                        <div className="flex flex-col items-end gap-1.5 pb-1">
                            <Label htmlFor="webhook-enabled" className="text-xs text-ink-muted">
                                Enabled
                            </Label>
                            <Switch
                                id="webhook-enabled"
                                disabled={readOnly}
                                checked={draft.enabled}
                                onCheckedChange={(checked) => patch({ enabled: checked })}
                                className="data-[state=checked]:bg-signal"
                            />
                        </div>
                    </div>

                    <div className="space-y-1.5">
                        <Label htmlFor="webhook-url">Endpoint URL</Label>
                        <Input
                            id="webhook-url"
                            type="url"
                            disabled={readOnly}
                            value={draft.url}
                            onChange={(e) => patch({ url: e.target.value })}
                            placeholder="https://hooks.fieldnotes.dev/crm"
                            className="font-mono text-[12.5px]"
                        />
                        <p className="text-xs text-ink-muted">
                            Receives <code className="font-mono">POST</code> JSON with{' '}
                            <code className="font-mono">X-Stoke-Event: form.submitted</code>. Private
                            IPs and loopback targets are blocked by Stoke SSRF protection.
                        </p>
                    </div>

                    <div className="space-y-1.5">
                        <Label htmlFor="webhook-secret-env">
                            HMAC-SHA256 signing secret env var (optional)
                        </Label>
                        <Input
                            id="webhook-secret-env"
                            disabled={readOnly}
                            value={draft.secret_env ?? ''}
                            onChange={(e) =>
                                patch({
                                    secret_env: e.target.value
                                        .toUpperCase()
                                        .replace(/[^A-Z0-9_]/g, '_'),
                                })
                            }
                            placeholder="STOKE_CRM_WEBHOOK_SECRET"
                            className="font-mono text-[12.5px]"
                        />
                        <p className="text-xs text-ink-muted">
                            Signs payloads with <code className="font-mono">X-Stoke-Signature</code>.
                            Store the actual secret value in <code className="font-mono">.env</code>.
                        </p>
                    </div>

                    <div className="space-y-1.5">
                        <Label htmlFor="webhook-timeout">Timeout (ms)</Label>
                        <Input
                            id="webhook-timeout"
                            type="number"
                            min={500}
                            max={30000}
                            disabled={readOnly}
                            value={draft.timeout_ms ?? 10000}
                            onChange={(e) =>
                                patch({ timeout_ms: Number(e.target.value) || 10000 })
                            }
                            className="w-36 font-mono text-[12.5px]"
                        />
                    </div>
                </div>

                <div className="flex shrink-0 items-center justify-between border-t border-border px-5 py-3.5">
                    {!isNew && onTest ? (
                        <Button
                            type="button"
                            variant="ghost"
                            size="sm"
                            disabled={testing}
                            onClick={async () => {
                                setTesting(true);
                                try {
                                    await onTest(buildFinal());
                                } finally {
                                    setTesting(false);
                                }
                            }}
                        >
                            {testing && <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />}
                            Send test webhook
                        </Button>
                    ) : (
                        <span />
                    )}
                    <div className="flex items-center gap-2">
                        <Button type="button" variant="outline" size="sm" onClick={onClose}>
                            Cancel
                        </Button>
                        {!readOnly && (
                            <Button type="submit" size="sm">
                                Save webhook
                            </Button>
                        )}
                    </div>
                </div>
            </form>
        </div>
    );
}
