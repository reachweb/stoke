import { Hash, Loader2, Plus, Trash2 } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { Switch } from '@/components/ui/switch';
import { summarizeConditionExpr } from '@/lib/conditionExpr';
import type { FormSlackRuleDto } from '@/types/forms';

export interface SlackRulesSectionProps {
    canManage: boolean;
    rules: FormSlackRuleDto[];
    envStatus: Record<string, boolean>;
    testingKey: string | null;
    onAdd: () => void;
    onToggle: (ruleId: string, enabled: boolean) => void;
    onEdit: (rule: FormSlackRuleDto) => void;
    onDelete: (ruleId: string) => void;
    onTest: (ruleId: string) => void;
}

export function SlackRulesSection({
    canManage,
    rules,
    envStatus,
    testingKey,
    onAdd,
    onToggle,
    onEdit,
    onDelete,
    onTest,
}: SlackRulesSectionProps) {
    return (
        <section className="overflow-hidden rounded-xl border border-border bg-surface">
            <div className="flex items-center justify-between gap-3 border-b border-border px-5 py-3.5">
                <div className="flex items-center gap-2.5">
                    <Hash className="h-4 w-4 text-ink-muted" strokeWidth={1.75} aria-hidden="true" />
                    <h2 className="text-[14px] font-semibold text-ink">Slack</h2>
                </div>
                {canManage && (
                    <Button
                        type="button"
                        variant="outline"
                        size="sm"
                        className="h-8 gap-1.5"
                        onClick={onAdd}
                    >
                        <Plus className="h-3.5 w-3.5" aria-hidden="true" />
                        <span>Add Slack rule</span>
                    </Button>
                )}
            </div>

            {rules.length === 0 ? (
                <div className="px-5 py-6 text-center text-[13px] text-ink-muted">
                    No Slack notifications configured.
                </div>
            ) : (
                <div className="divide-y divide-border">
                    {rules.map((rule) => {
                        const condLabel = summarizeConditionExpr(rule.send_when);
                        const envName = rule.webhook_env || 'SLACK_BOT_TOKEN';
                        const configured = Boolean(envStatus[envName]);
                        const isTesting = testingKey === `slack:${rule.id}`;
                        return (
                            <div
                                key={rule.id}
                                className="flex items-start justify-between gap-4 px-5 py-4"
                            >
                                <div className="flex min-w-0 items-start gap-3.5">
                                    <Switch
                                        disabled={!canManage}
                                        checked={rule.enabled}
                                        onCheckedChange={(checked) => onToggle(rule.id, checked)}
                                        className="mt-0.5 data-[state=checked]:bg-signal"
                                        aria-label={`Toggle ${rule.name}`}
                                    />
                                    <div className="min-w-0 space-y-1.5">
                                        <div className="text-[13.5px] font-semibold text-ink">
                                            {rule.name}
                                        </div>
                                        <dl className="grid grid-cols-[72px_1fr] gap-y-1 text-[12.5px]">
                                            <dt className="text-ink-muted">
                                                {rule.webhook_env ? 'Webhook' : 'Channel'}
                                            </dt>
                                            <dd className="flex flex-wrap items-center gap-2">
                                                <span className="font-mono text-[12px] text-ink">
                                                    {rule.webhook_env ?? rule.channel ?? '—'}
                                                </span>
                                                <span className="text-ink-muted">
                                                    {rule.webhook_env
                                                        ? 'environment variable'
                                                        : 'via SLACK_BOT_TOKEN'}
                                                </span>
                                                {!configured && (
                                                    <span className="rounded border border-warning-border bg-warning-soft px-1.5 py-0.5 text-[11px] font-medium text-draft">
                                                        Not set in .env
                                                    </span>
                                                )}
                                            </dd>
                                            {condLabel && (
                                                <>
                                                    <dt className="text-ink-muted">Sent when</dt>
                                                    <dd>
                                                        <span className="rounded bg-subtle px-2 py-0.5 font-mono text-[11.5px] text-ink">
                                                            {condLabel}
                                                        </span>
                                                    </dd>
                                                </>
                                            )}
                                        </dl>
                                    </div>
                                </div>

                                {canManage && (
                                    <div className="flex shrink-0 items-center gap-1.5">
                                        <Button
                                            type="button"
                                            variant="outline"
                                            size="sm"
                                            className="h-7 px-2.5 text-xs"
                                            disabled={isTesting}
                                            onClick={() => onTest(rule.id)}
                                        >
                                            {isTesting && (
                                                <Loader2 className="mr-1 h-3 w-3 animate-spin" />
                                            )}
                                            Test
                                        </Button>
                                        <Button
                                            type="button"
                                            variant="outline"
                                            size="sm"
                                            className="h-7 px-2.5 text-xs"
                                            onClick={() => onEdit(rule)}
                                        >
                                            Edit
                                        </Button>
                                        <button
                                            type="button"
                                            aria-label={`Delete ${rule.name}`}
                                            onClick={() => onDelete(rule.id)}
                                            className="grid h-7 w-7 place-items-center rounded text-ink-muted hover:bg-danger-soft hover:text-danger"
                                        >
                                            <Trash2 className="h-3.5 w-3.5" />
                                        </button>
                                    </div>
                                )}
                            </div>
                        );
                    })}
                </div>
            )}
        </section>
    );
}
