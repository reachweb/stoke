import { Link } from '@inertiajs/react';
import { Loader2, Mail, MoreHorizontal, Paperclip, Plus, Trash2 } from 'lucide-react';
import { Button } from '@/components/ui/button';
import {
    DropdownMenu,
    DropdownMenuContent,
    DropdownMenuItem,
    DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import { Switch } from '@/components/ui/switch';
import { summarizeConditionExpr } from '@/lib/conditionExpr';
import type { FormEmailRuleDto, MailHealthSummaryDto } from '@/types/forms';

export interface EmailRulesSectionProps {
    cpPrefix: string;
    canManage: boolean;
    mailHealth: MailHealthSummaryDto;
    rules: FormEmailRuleDto[];
    testingKey: string | null;
    onAdd: () => void;
    onToggle: (ruleId: string, enabled: boolean) => void;
    onEdit: (rule: FormEmailRuleDto) => void;
    onDelete: (ruleId: string) => void;
    onTest: (ruleId: string) => void;
}

export function EmailRulesSection({
    cpPrefix,
    canManage,
    mailHealth,
    rules,
    testingKey,
    onAdd,
    onToggle,
    onEdit,
    onDelete,
    onTest,
}: EmailRulesSectionProps) {
    return (
        <section className="overflow-hidden rounded-xl border border-border bg-surface">
            <div className="flex flex-wrap items-center justify-between gap-3 border-b border-border px-5 py-3.5">
                <div className="flex items-center gap-2.5">
                    <Mail className="h-4 w-4 text-ink-muted" strokeWidth={1.75} aria-hidden="true" />
                    <h2 className="text-[14px] font-semibold text-ink">Email notifications</h2>
                    <span className="rounded bg-subtle px-2 py-0.5 text-[11.5px] font-medium text-ink-secondary">
                        {mailHealth?.displayLabel || `${mailHealth?.driver ?? 'log'} · queued`}
                    </span>
                    <Link
                        href={`${cpPrefix}/settings`}
                        className="text-[12px] font-medium text-ink-muted underline decoration-border underline-offset-4 hover:text-ink"
                    >
                        Settings
                    </Link>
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
                        <span>Add email</span>
                    </Button>
                )}
            </div>

            {rules.length === 0 ? (
                <div className="px-5 py-7 text-center text-[13px] text-ink-muted">
                    No email notifications configured yet. Add an admin alert or visitor
                    auto-responder.
                </div>
            ) : (
                <div className="divide-y divide-border">
                    {rules.map((rule) => {
                        const condLabel = summarizeConditionExpr(rule.send_when);
                        const isTesting = testingKey === `email:${rule.id}`;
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
                                        <div className="flex flex-wrap items-center gap-2">
                                            <span className="text-[13.5px] font-semibold text-ink">
                                                {rule.name}
                                            </span>
                                            {rule.attach_files && (
                                                <span className="inline-flex items-center gap-1 rounded bg-subtle px-1.5 py-0.5 text-[11px] font-medium text-ink-secondary">
                                                    <Paperclip className="h-3 w-3" />
                                                    Attach files
                                                </span>
                                            )}
                                        </div>
                                        <dl className="grid grid-cols-[72px_1fr] gap-y-1 text-[12.5px]">
                                            <dt className="text-ink-muted">To</dt>
                                            <dd className="flex flex-wrap items-center gap-x-3 gap-y-0.5 text-ink">
                                                <span className="font-mono text-[12px]">
                                                    {rule.to.join(', ') || '—'}
                                                </span>
                                                {rule.reply_to && (
                                                    <span className="text-ink-muted">
                                                        Reply-To{' '}
                                                        <span className="font-mono text-[12px] text-ink">
                                                            {rule.reply_to}
                                                        </span>
                                                    </span>
                                                )}
                                                {rule.body_mode === 'template' && rule.template && (
                                                    <span className="text-ink-muted">
                                                        Template{' '}
                                                        <span className="font-mono text-[12px] text-ink">
                                                            {rule.template}
                                                        </span>
                                                    </span>
                                                )}
                                            </dd>
                                            <dt className="text-ink-muted">Subject</dt>
                                            <dd className="truncate text-ink">{rule.subject}</dd>
                                            <dt className="text-ink-muted">
                                                {condLabel ? 'Sent when' : 'Sent'}
                                            </dt>
                                            <dd>
                                                {condLabel ? (
                                                    <span className="rounded bg-subtle px-2 py-0.5 font-mono text-[11.5px] text-ink">
                                                        {condLabel}
                                                    </span>
                                                ) : (
                                                    <span className="text-ink-secondary">
                                                        On every submission
                                                    </span>
                                                )}
                                            </dd>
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
                                        <DropdownMenu>
                                            <DropdownMenuTrigger asChild>
                                                <button
                                                    type="button"
                                                    aria-label={`More actions for ${rule.name}`}
                                                    className="grid h-7 w-7 place-items-center rounded text-ink-muted hover:bg-interactive-hover hover:text-ink"
                                                >
                                                    <MoreHorizontal className="h-4 w-4" />
                                                </button>
                                            </DropdownMenuTrigger>
                                            <DropdownMenuContent align="end">
                                                <DropdownMenuItem
                                                    className="text-danger focus:text-danger"
                                                    onSelect={() => onDelete(rule.id)}
                                                >
                                                    <Trash2 className="mr-2 h-3.5 w-3.5" />
                                                    Delete rule
                                                </DropdownMenuItem>
                                            </DropdownMenuContent>
                                        </DropdownMenu>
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
