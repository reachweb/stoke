import * as React from 'react';
import { ArrowLeft, Loader2, X } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Switch } from '@/components/ui/switch';
import { cn } from '@/lib/utils';
import type { FormFieldVariableDto, FormSlackRuleDto } from '@/types/forms';

export interface SlackRuleSlideoutProps {
    open: boolean;
    rule: FormSlackRuleDto | null;
    isNew: boolean;
    fieldVariables: FormFieldVariableDto[];
    onClose: () => void;
    onSave: (rule: FormSlackRuleDto) => void;
    onTest?: (rule: FormSlackRuleDto) => Promise<void>;
    readOnly?: boolean;
}

export function SlackRuleSlideout({
    open,
    rule,
    isNew,
    fieldVariables,
    onClose,
    onSave,
    onTest,
    readOnly = false,
}: SlackRuleSlideoutProps) {
    const [draft, setDraft] = React.useState<FormSlackRuleDto | null>(rule);
    const [mode, setMode] = React.useState<'webhook' | 'channel'>('webhook');
    const [testing, setTesting] = React.useState(false);

    React.useEffect(() => {
        if (open && rule) {
            setDraft({ ...rule });
            setMode(rule.channel && !rule.webhook_env ? 'channel' : 'webhook');
        }
    }, [open, rule]);

    if (!open || !draft) return null;

    const patch = (p: Partial<FormSlackRuleDto>) =>
        setDraft((prev) => (prev ? { ...prev, ...p } : prev));

    const buildFinal = (): FormSlackRuleDto => ({
        ...draft,
        name: draft.name.trim() || '#editorial-inbox',
        webhook_env: mode === 'webhook' ? draft.webhook_env?.trim() || null : null,
        channel: mode === 'channel' ? draft.channel?.trim() || null : null,
        message: draft.message?.trim() || null,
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
            aria-label={isNew ? 'Add Slack rule' : 'Edit Slack rule'}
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
                        {isNew ? 'Add Slack rule' : 'Edit Slack rule'}
                    </h2>
                </div>

                <div className="flex-1 space-y-4 overflow-y-auto px-5 py-4">
                    <div className="flex items-end gap-4">
                        <div className="flex-1 space-y-1.5">
                            <Label htmlFor="slack-rule-name">Rule label</Label>
                            <Input
                                id="slack-rule-name"
                                disabled={readOnly}
                                value={draft.name}
                                onChange={(e) => patch({ name: e.target.value })}
                                placeholder="#editorial-inbox"
                            />
                        </div>
                        <div className="flex flex-col items-end gap-1.5 pb-1">
                            <Label htmlFor="slack-rule-enabled" className="text-xs text-ink-muted">
                                Enabled
                            </Label>
                            <Switch
                                id="slack-rule-enabled"
                                disabled={readOnly}
                                checked={draft.enabled}
                                onCheckedChange={(checked) => patch({ enabled: checked })}
                                className="data-[state=checked]:bg-signal"
                            />
                        </div>
                    </div>

                    <div className="space-y-2">
                        <Label>Delivery method</Label>
                        <div className="grid grid-cols-2 gap-1 rounded-md border border-border bg-subtle p-0.5">
                            {(
                                [
                                    { key: 'webhook', label: 'Incoming webhook (.env)' },
                                    { key: 'channel', label: 'Bot channel (SLACK_BOT_TOKEN)' },
                                ] as const
                            ).map((m) => (
                                <button
                                    key={m.key}
                                    type="button"
                                    disabled={readOnly}
                                    onClick={() => setMode(m.key)}
                                    className={cn(
                                        'rounded py-1.5 text-xs font-medium',
                                        mode === m.key
                                            ? 'bg-surface text-ink shadow-xs'
                                            : 'text-ink-muted hover:text-ink',
                                    )}
                                >
                                    {m.label}
                                </button>
                            ))}
                        </div>
                    </div>

                    {mode === 'webhook' ? (
                        <div className="space-y-1.5">
                            <Label htmlFor="slack-webhook-env">
                                Webhook environment variable name
                            </Label>
                            <Input
                                id="slack-webhook-env"
                                disabled={readOnly}
                                value={draft.webhook_env ?? ''}
                                onChange={(e) =>
                                    patch({
                                        webhook_env: e.target.value.toUpperCase().replace(/[^A-Z0-9_]/g, '_'),
                                    })
                                }
                                placeholder="STOKE_SLACK_EDITORIAL_WEBHOOK"
                                className="font-mono text-[12.5px]"
                            />
                            <p className="text-xs text-ink-muted">
                                Store the actual Slack Incoming Webhook URL in <code className="font-mono">.env</code>{' '}
                                — Stoke never writes webhook URLs or secrets to Git-tracked YAML.
                            </p>
                        </div>
                    ) : (
                        <div className="space-y-1.5">
                            <Label htmlFor="slack-channel">Channel ID or #channel</Label>
                            <Input
                                id="slack-channel"
                                disabled={readOnly}
                                value={draft.channel ?? ''}
                                onChange={(e) => patch({ channel: e.target.value })}
                                placeholder="#editorial-inbox"
                                className="font-mono text-[12.5px]"
                            />
                            <p className="text-xs text-ink-muted">
                                Uses <code className="font-mono">SLACK_BOT_TOKEN</code> from your environment.
                            </p>
                        </div>
                    )}

                    <div className="space-y-1.5">
                        <Label htmlFor="slack-message">Intro message (optional)</Label>
                        <Input
                            id="slack-message"
                            disabled={readOnly}
                            value={draft.message ?? ''}
                            onChange={(e) => patch({ message: e.target.value })}
                            placeholder="New submission from {name} ({topic})"
                        />
                        {fieldVariables.length > 0 && !readOnly && (
                            <div className="flex flex-wrap gap-1.5 pt-0.5">
                                {fieldVariables.slice(0, 5).map((v) => (
                                    <button
                                        key={v.handle}
                                        type="button"
                                        onClick={() =>
                                            patch({
                                                message: `${draft.message ?? ''}{${v.handle}}`,
                                            })
                                        }
                                        className="rounded border border-border bg-subtle px-2 py-0.5 font-mono text-[11px] text-ink-secondary hover:text-ink"
                                    >
                                        + {`{${v.handle}}`}
                                    </button>
                                ))}
                            </div>
                        )}
                    </div>

                    <div className="flex items-center justify-between border-t border-border pt-3">
                        <div>
                            <div className="text-[13px] font-medium text-ink">
                                Include submitted fields
                            </div>
                            <div className="text-xs text-ink-muted">
                                Format answers as escaped Slack Block Kit field rows.
                            </div>
                        </div>
                        <Switch
                            disabled={readOnly}
                            checked={draft.include_fields !== false}
                            onCheckedChange={(checked) => patch({ include_fields: checked })}
                            className="data-[state=checked]:bg-signal"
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
                            Send test message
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
                                Save Slack rule
                            </Button>
                        )}
                    </div>
                </div>
            </form>
        </div>
    );
}
