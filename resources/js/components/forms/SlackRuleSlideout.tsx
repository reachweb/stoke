import * as React from 'react';
import { ArrowLeft, Loader2, X } from 'lucide-react';
import { FormSlideout } from '@/components/forms/FormSlideout';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { SheetTitle } from '@/components/ui/sheet';
import { Switch } from '@/components/ui/switch';
import { cn } from '@/lib/utils';
import type { FormFieldVariableDto, FormSlackRuleDto } from '@/types/forms';

export interface SlackRuleSlideoutProps {
    open: boolean;
    rule: FormSlackRuleDto | null;
    isNew: boolean;
    fieldVariables: FormFieldVariableDto[];
    onClose: () => void;
    onSave: (rule: FormSlackRuleDto) => Promise<boolean> | void;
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
    const [dirty, setDirty] = React.useState(false);
    const [saving, setSaving] = React.useState(false);
    const [testing, setTesting] = React.useState(false);

    React.useEffect(() => {
        if (open && rule) {
            setDraft({ ...rule });
            setMode(rule.channel && !rule.webhook_env ? 'channel' : 'webhook');
            setDirty(false);
        }
    }, [open, rule]);

    const patch = (p: Partial<FormSlackRuleDto>) => {
        setDraft((prev) => (prev ? { ...prev, ...p } : prev));
        setDirty(true);
    };

    const buildFinal = (): FormSlackRuleDto => {
        const cur = draft!;
        return {
            ...cur,
            name: cur.name.trim() || '#editorial-inbox',
            webhook_env: mode === 'webhook' ? cur.webhook_env?.trim() || null : null,
            channel: mode === 'channel' ? cur.channel?.trim() || null : null,
            message: cur.message?.trim() || null,
        };
    };

    const handleSubmit = async (e: React.FormEvent) => {
        e.preventDefault();
        if (!draft || saving) return;
        setSaving(true);
        try {
            const ok = await onSave(buildFinal());
            if (ok !== false) setDirty(false);
        } finally {
            setSaving(false);
        }
    };

    const title = isNew ? 'Add Slack rule' : 'Edit Slack rule';

    return (
        <FormSlideout
            open={open && Boolean(draft)}
            onClose={onClose}
            title={title}
            description="Configure Slack incoming webhook or bot channel notifications."
            renderSrTitle={false}
            preventClose={saving}
        >
            {draft && (
                <form onSubmit={(e) => void handleSubmit(e)} className="flex h-full flex-col">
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
                        <SheetTitle className="mt-2 text-[17px] font-semibold text-ink">
                            {title}
                        </SheetTitle>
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
                                <Label
                                    htmlFor="slack-rule-enabled"
                                    className="text-xs text-ink-muted"
                                >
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
                                        onClick={() => {
                                            setMode(m.key);
                                            setDirty(true);
                                        }}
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
                                            webhook_env: e.target.value
                                                .toUpperCase()
                                                .replace(/[^A-Z0-9_]/g, '_'),
                                        })
                                    }
                                    placeholder="STOKE_SLACK_EDITORIAL_WEBHOOK"
                                    className="font-mono text-[12.5px]"
                                />
                                <p className="text-xs text-ink-muted">
                                    Store the actual Slack Incoming Webhook URL in{' '}
                                    <code className="font-mono">.env</code> (prefixed with{' '}
                                    <code className="font-mono">SLACK_WEBHOOK_*</code> or{' '}
                                    <code className="font-mono">STOKE_SLACK_*</code>) — Stoke never
                                    writes webhook URLs or secrets to Git-tracked YAML.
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
                                    Uses <code className="font-mono">SLACK_BOT_TOKEN</code> from
                                    your environment.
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
                                title={dirty ? 'Save changes before testing' : undefined}
                                disabled={testing || saving || dirty}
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
                            <Button
                                type="button"
                                variant="outline"
                                size="sm"
                                disabled={saving}
                                onClick={onClose}
                            >
                                Cancel
                            </Button>
                            {!readOnly && (
                                <Button type="submit" size="sm" disabled={saving}>
                                    {saving && (
                                        <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />
                                    )}
                                    Save Slack rule
                                </Button>
                            )}
                        </div>
                    </div>
                </form>
            )}
        </FormSlideout>
    );
}
