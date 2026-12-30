import * as React from 'react';
import {
    ArrowLeft,
    ChevronDown,
    ChevronRight,
    FileCode2,
    Loader2,
    Plus,
    X,
} from 'lucide-react';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Switch } from '@/components/ui/switch';
import { Textarea } from '@/components/ui/textarea';
import { cn } from '@/lib/utils';
import type {
    ConditionExprDto,
    EmailBodyMode,
    FormEmailRuleDto,
    FormFieldVariableDto,
} from '@/types/forms';

export interface EmailRuleSlideoutProps {
    open: boolean;
    rule: FormEmailRuleDto | null;
    isNew: boolean;
    fieldVariables: FormFieldVariableDto[];
    onClose: () => void;
    onSave: (rule: FormEmailRuleDto) => void;
    onTest?: (rule: FormEmailRuleDto) => Promise<void>;
    readOnly?: boolean;
}

interface SimpleRuleRow {
    field: string;
    operator: 'equals' | 'not_equals' | 'contains' | 'truthy';
    value: string;
}

function extractConditionRows(cond: ConditionExprDto | null | undefined): SimpleRuleRow[] {
    if (!cond || typeof cond !== 'object') return [];
    const rec = cond as Record<string, unknown>;
    if (Array.isArray(rec.all)) {
        return rec.all.flatMap((c) => extractConditionRows(c as ConditionExprDto));
    }
    if (typeof rec.field === 'string') {
        if ('equals' in rec) {
            return [{ field: rec.field, operator: 'equals', value: String(rec.equals ?? '') }];
        }
        if ('not_equals' in rec) {
            return [
                { field: rec.field, operator: 'not_equals', value: String(rec.not_equals ?? '') },
            ];
        }
        if ('contains' in rec) {
            return [{ field: rec.field, operator: 'contains', value: String(rec.contains ?? '') }];
        }
        if ('truthy' in rec) {
            return [{ field: rec.field, operator: 'truthy', value: '' }];
        }
    }
    return [];
}

function serializeConditionRows(rows: SimpleRuleRow[]): ConditionExprDto | null {
    const valid = rows.filter((r) => r.field.trim().length > 0);
    if (valid.length === 0) return null;
    const exprs: ConditionExprDto[] = valid.map((r) => {
        const coerced: unknown =
            r.value === 'true' ? true : r.value === 'false' ? false : r.value;
        switch (r.operator) {
            case 'equals':
                return { field: r.field, equals: coerced };
            case 'not_equals':
                return { field: r.field, not_equals: coerced };
            case 'contains':
                return { field: r.field, contains: r.value };
            case 'truthy':
                return { field: r.field, truthy: true };
        }
    });
    return exprs.length === 1 ? exprs[0] : { all: exprs };
}

/**
 * 560px right slideout for editing/creating an Email Connect notification matching
 * Paraframe `F7` (`frame:qdyu0to0bt`).
 */
export function EmailRuleSlideout({
    open,
    rule,
    isNew,
    fieldVariables,
    onClose,
    onSave,
    onTest,
    readOnly = false,
}: EmailRuleSlideoutProps) {
    const [draft, setDraft] = React.useState<FormEmailRuleDto | null>(rule);
    const [toInput, setToInput] = React.useState('');
    const [ccOpen, setCcOpen] = React.useState(false);
    const [ccText, setCcText] = React.useState('');
    const [bccText, setBccText] = React.useState('');
    const [condOpen, setCondOpen] = React.useState(false);
    const [condRows, setCondRows] = React.useState<SimpleRuleRow[]>([]);
    const [dirty, setDirty] = React.useState(false);
    const [testing, setTesting] = React.useState(false);

    React.useEffect(() => {
        if (open && rule) {
            setDraft({ ...rule, to: [...rule.to] });
            setToInput('');
            setCcOpen(Boolean((rule.cc?.length ?? 0) > 0 || (rule.bcc?.length ?? 0) > 0));
            setCcText((rule.cc ?? []).join(', '));
            setBccText((rule.bcc ?? []).join(', '));
            const rows = extractConditionRows(rule.send_when);
            setCondRows(rows);
            setCondOpen(rows.length > 0);
            setDirty(false);
        }
    }, [open, rule]);

    if (!open || !draft) return null;

    const patchDraft = (patch: Partial<FormEmailRuleDto>) => {
        setDraft((prev) => (prev ? { ...prev, ...patch } : prev));
        setDirty(true);
    };

    const addRecipient = (raw: string) => {
        const cleaned = raw.trim();
        if (!cleaned) return;
        if (!draft.to.includes(cleaned)) {
            patchDraft({ to: [...draft.to, cleaned] });
        }
        setToInput('');
    };

    const buildFinalRule = (): FormEmailRuleDto => {
        const finalTo = [...draft.to];
        if (toInput.trim() && !finalTo.includes(toInput.trim())) {
            finalTo.push(toInput.trim());
        }
        const splitCsv = (s: string) =>
            s
                .split(',')
                .map((x) => x.trim())
                .filter(Boolean);
        return {
            ...draft,
            name: draft.name.trim() || 'Email notification',
            to: finalTo,
            cc: splitCsv(ccText),
            bcc: splitCsv(bccText),
            reply_to: draft.reply_to?.trim() || null,
            send_when: serializeConditionRows(condRows),
        };
    };

    const handleSubmit = (e: React.FormEvent) => {
        e.preventDefault();
        onSave(buildFinalRule());
    };

    const handleTestClick = async () => {
        if (!onTest || testing) return;
        setTesting(true);
        try {
            await onTest(buildFinalRule());
        } finally {
            setTesting(false);
        }
    };

    const quickVars = fieldVariables.slice(0, 5);

    return (
        <div
            className="fixed inset-0 z-50 flex justify-end bg-black/35"
            onClick={onClose}
            role="dialog"
            aria-modal="true"
            aria-label={isNew ? 'New email notification' : 'Edit email notification'}
        >
            <form
                onSubmit={handleSubmit}
                onClick={(e) => e.stopPropagation()}
                className="flex h-full w-full max-w-[560px] flex-col rounded-l-xl border-l border-border bg-surface shadow-2xl"
            >
                {/* Header (`F7`) */}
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
                    <h2 className="mt-2 text-[17px] font-semibold tracking-[-0.01em] text-ink">
                        {isNew ? 'Add email notification' : 'Edit email notification'}
                    </h2>
                </div>

                {/* Body */}
                <div className="flex-1 space-y-4 overflow-y-auto px-5 py-4">
                    {/* Name + Enabled */}
                    <div className="flex items-end gap-4">
                        <div className="flex-1 space-y-1.5">
                            <Label htmlFor="email-rule-name">Name</Label>
                            <Input
                                id="email-rule-name"
                                disabled={readOnly}
                                value={draft.name}
                                onChange={(e) => patchDraft({ name: e.target.value })}
                                placeholder="Editorial team alert"
                                className="h-9"
                            />
                        </div>
                        <div className="flex flex-col items-end gap-1.5 pb-1">
                            <Label htmlFor="email-rule-enabled" className="text-xs text-ink-muted">
                                Enabled
                            </Label>
                            <Switch
                                id="email-rule-enabled"
                                disabled={readOnly}
                                checked={draft.enabled}
                                onCheckedChange={(checked) => patchDraft({ enabled: checked })}
                                className="data-[state=checked]:bg-signal"
                            />
                        </div>
                    </div>

                    {/* To tag input + CC/BCC toggle + clickable field variable chips */}
                    <div className="space-y-1.5">
                        <div className="flex items-center justify-between">
                            <Label htmlFor="email-rule-to">To</Label>
                            <button
                                type="button"
                                onClick={() => setCcOpen((p) => !p)}
                                className="inline-flex items-center gap-1 text-xs text-ink-muted hover:text-ink"
                            >
                                {ccOpen ? (
                                    <ChevronDown className="h-3 w-3" />
                                ) : (
                                    <ChevronRight className="h-3 w-3" />
                                )}
                                <span>CC / BCC</span>
                            </button>
                        </div>
                        <div className="flex flex-wrap items-center gap-1.5 rounded-md border border-border bg-surface p-1.5 dark:bg-subtle">
                            {draft.to.map((addr) => (
                                <span
                                    key={addr}
                                    className="inline-flex items-center gap-1 rounded bg-subtle px-2 py-0.5 font-mono text-[12px] text-ink dark:bg-surface"
                                >
                                    <span>{addr}</span>
                                    {!readOnly && (
                                        <button
                                            type="button"
                                            onClick={() =>
                                                patchDraft({
                                                    to: draft.to.filter((x) => x !== addr),
                                                })
                                            }
                                            aria-label={`Remove ${addr}`}
                                            className="text-ink-muted hover:text-ink"
                                        >
                                            <X className="h-3 w-3" />
                                        </button>
                                    )}
                                </span>
                            ))}
                            <input
                                id="email-rule-to"
                                disabled={readOnly}
                                value={toInput}
                                onChange={(e) => setToInput(e.target.value)}
                                onKeyDown={(e) => {
                                    if (e.key === 'Enter' || e.key === ',') {
                                        e.preventDefault();
                                        addRecipient(toInput);
                                    }
                                }}
                                onBlur={() => {
                                    if (toInput.trim()) addRecipient(toInput);
                                }}
                                placeholder={draft.to.length === 0 ? 'editorial@example.com' : ''}
                                className="min-w-[120px] flex-1 bg-transparent px-1 py-0.5 font-mono text-[12.5px] text-ink outline-none placeholder:text-ink-muted"
                            />
                        </div>
                        {quickVars.length > 0 && !readOnly && (
                            <div className="flex flex-wrap items-center gap-1.5 pt-0.5">
                                {quickVars.map((v) => (
                                    <button
                                        key={v.handle}
                                        type="button"
                                        onClick={() => addRecipient(`{${v.handle}}`)}
                                        className="rounded border border-border bg-subtle px-2 py-0.5 font-mono text-[11px] text-ink-secondary transition-colors hover:border-border-strong hover:text-ink"
                                    >
                                        + {`{${v.handle}}`}
                                    </button>
                                ))}
                            </div>
                        )}
                    </div>

                    {ccOpen && (
                        <div className="grid grid-cols-2 gap-3">
                            <div className="space-y-1">
                                <Label htmlFor="email-rule-cc" className="text-xs">
                                    CC (comma-separated)
                                </Label>
                                <Input
                                    id="email-rule-cc"
                                    disabled={readOnly}
                                    value={ccText}
                                    onChange={(e) => {
                                        setCcText(e.target.value);
                                        setDirty(true);
                                    }}
                                    className="h-8 font-mono text-xs"
                                />
                            </div>
                            <div className="space-y-1">
                                <Label htmlFor="email-rule-bcc" className="text-xs">
                                    BCC (comma-separated)
                                </Label>
                                <Input
                                    id="email-rule-bcc"
                                    disabled={readOnly}
                                    value={bccText}
                                    onChange={(e) => {
                                        setBccText(e.target.value);
                                        setDirty(true);
                                    }}
                                    className="h-8 font-mono text-xs"
                                />
                            </div>
                        </div>
                    )}

                    {/* Reply-To + Subject */}
                    <div className="grid grid-cols-12 gap-3">
                        <div className="col-span-4 space-y-1.5">
                            <Label htmlFor="email-rule-reply-to">Reply-To</Label>
                            <Input
                                id="email-rule-reply-to"
                                disabled={readOnly}
                                value={draft.reply_to ?? ''}
                                onChange={(e) => patchDraft({ reply_to: e.target.value })}
                                placeholder="{email}"
                                className="h-9 font-mono text-[12.5px]"
                            />
                        </div>
                        <div className="col-span-8 space-y-1.5">
                            <Label htmlFor="email-rule-subject">Subject</Label>
                            <Input
                                id="email-rule-subject"
                                disabled={readOnly}
                                value={draft.subject}
                                onChange={(e) => patchDraft({ subject: e.target.value })}
                                placeholder="New contact from {name}: {topic}"
                                className="h-9"
                            />
                        </div>
                    </div>

                    {/* Body mode */}
                    <div className="space-y-2">
                        <Label>Body</Label>
                        <div className="grid grid-cols-3 gap-1 rounded-md border border-border bg-subtle p-0.5">
                            {(
                                [
                                    { key: 'summary', label: 'Built-in summary' },
                                    { key: 'markdown', label: 'Custom Markdown' },
                                    { key: 'template', label: 'MiniJinja template' },
                                ] as ReadonlyArray<{ key: EmailBodyMode; label: string }>
                            ).map((mode) => (
                                <button
                                    key={mode.key}
                                    type="button"
                                    disabled={readOnly}
                                    onClick={() => patchDraft({ body_mode: mode.key })}
                                    className={cn(
                                        'rounded py-1.5 text-[12px] font-medium transition-colors',
                                        draft.body_mode === mode.key
                                            ? 'bg-surface text-ink shadow-xs'
                                            : 'text-ink-muted hover:text-ink-secondary',
                                    )}
                                >
                                    {mode.label}
                                </button>
                            ))}
                        </div>

                        {draft.body_mode === 'template' && (
                            <div className="relative">
                                <FileCode2
                                    className="pointer-events-none absolute top-1/2 left-2.5 h-3.5 w-3.5 -translate-y-1/2 text-ink-muted"
                                    aria-hidden="true"
                                />
                                <Input
                                    disabled={readOnly}
                                    value={draft.template ?? ''}
                                    onChange={(e) => patchDraft({ template: e.target.value })}
                                    placeholder="emails/contact_admin.html"
                                    className="h-9 pl-8 font-mono text-[12.5px]"
                                />
                            </div>
                        )}

                        {draft.body_mode === 'markdown' && (
                            <Textarea
                                disabled={readOnly}
                                rows={4}
                                value={draft.markdown_body ?? ''}
                                onChange={(e) => patchDraft({ markdown_body: e.target.value })}
                                placeholder="Hi {name}, thanks for reaching out…"
                                className="font-mono text-[12.5px]"
                            />
                        )}
                    </div>

                    {/* Attach uploaded files */}
                    <div className="flex items-center justify-between gap-4 border-t border-border pt-3">
                        <div>
                            <div className="text-[13px] font-medium text-ink">
                                Attach uploaded files
                            </div>
                            <div className="text-[12px] text-ink-muted">
                                Respects {draft.max_attachment_mb ?? 10} MB mail limit
                            </div>
                        </div>
                        <Switch
                            disabled={readOnly}
                            checked={Boolean(draft.attach_files)}
                            onCheckedChange={(checked) => patchDraft({ attach_files: checked })}
                            className="data-[state=checked]:bg-signal"
                        />
                    </div>

                    {/* Conditional send (`send_when`) */}
                    <div className="border-t border-border pt-3">
                        <button
                            type="button"
                            onClick={() => setCondOpen((p) => !p)}
                            className="flex w-full items-center justify-between text-left text-[13px] font-medium text-ink"
                        >
                            <span className="inline-flex items-center gap-1.5">
                                {condOpen ? (
                                    <ChevronDown className="h-3.5 w-3.5 text-ink-muted" />
                                ) : (
                                    <ChevronRight className="h-3.5 w-3.5 text-ink-muted" />
                                )}
                                <span>Conditional send</span>
                            </span>
                            <span className="font-mono text-[11.5px] font-normal text-ink-muted">
                                send_when
                            </span>
                        </button>

                        {condOpen && (
                            <div className="mt-2.5 space-y-2 rounded-lg border border-border bg-subtle/50 p-3">
                                <div className="text-[12px] text-ink-muted">
                                    Match <span className="font-medium text-ink">all</span> of these
                                    conditions
                                </div>
                                {condRows.map((row, idx) => (
                                    <div key={idx} className="flex items-center gap-1.5">
                                        <select
                                            disabled={readOnly}
                                            value={row.field}
                                            onChange={(e) => {
                                                const next = [...condRows];
                                                next[idx] = { ...row, field: e.target.value };
                                                setCondRows(next);
                                                setDirty(true);
                                            }}
                                            className="h-8 flex-1 rounded border border-border bg-surface px-2 font-mono text-xs text-ink"
                                        >
                                            <option value="">Select field…</option>
                                            {fieldVariables.map((v) => (
                                                <option key={v.handle} value={v.handle}>
                                                    {v.handle}
                                                </option>
                                            ))}
                                        </select>
                                        <select
                                            disabled={readOnly}
                                            value={row.operator}
                                            onChange={(e) => {
                                                const next = [...condRows];
                                                next[idx] = {
                                                    ...row,
                                                    operator: e.target.value as SimpleRuleRow['operator'],
                                                };
                                                setCondRows(next);
                                                setDirty(true);
                                            }}
                                            className="h-8 rounded border border-border bg-surface px-2 text-xs text-ink"
                                        >
                                            <option value="equals">equals</option>
                                            <option value="not_equals">not equals</option>
                                            <option value="contains">contains</option>
                                            <option value="truthy">is true</option>
                                        </select>
                                        {row.operator !== 'truthy' && (
                                            <Input
                                                disabled={readOnly}
                                                value={row.value}
                                                onChange={(e) => {
                                                    const next = [...condRows];
                                                    next[idx] = { ...row, value: e.target.value };
                                                    setCondRows(next);
                                                    setDirty(true);
                                                }}
                                                placeholder="Partnerships"
                                                className="h-8 flex-1 text-xs"
                                            />
                                        )}
                                        <button
                                            type="button"
                                            disabled={readOnly}
                                            onClick={() => {
                                                setCondRows(condRows.filter((_, i) => i !== idx));
                                                setDirty(true);
                                            }}
                                            aria-label="Remove condition"
                                            className="grid h-8 w-7 place-items-center rounded text-ink-muted hover:text-danger"
                                        >
                                            <X className="h-3.5 w-3.5" />
                                        </button>
                                    </div>
                                ))}
                                {!readOnly && (
                                    <button
                                        type="button"
                                        onClick={() => {
                                            setCondRows((prev) => [
                                                ...prev,
                                                {
                                                    field: fieldVariables[0]?.handle ?? '',
                                                    operator: 'equals',
                                                    value: '',
                                                },
                                            ]);
                                            setDirty(true);
                                        }}
                                        className="inline-flex items-center gap-1 text-xs font-medium text-ink-secondary hover:text-ink"
                                    >
                                        <Plus className="h-3.5 w-3.5" /> Add condition
                                    </button>
                                )}
                            </div>
                        )}
                    </div>
                </div>

                {/* Footer (`F7`) */}
                <div className="flex shrink-0 items-center justify-between gap-3 border-t border-border px-5 py-3.5">
                    {!isNew && onTest ? (
                        <Button
                            type="button"
                            variant="ghost"
                            size="sm"
                            onClick={() => void handleTestClick()}
                            disabled={testing}
                            className="text-ink-secondary"
                        >
                            {testing && <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />}
                            Send test email
                        </Button>
                    ) : (
                        <span />
                    )}

                    <div className="flex items-center gap-2.5">
                        {dirty && (
                            <span className="inline-flex items-center gap-1.5 text-xs text-ink-muted">
                                <span className="h-1.5 w-1.5 rounded-full bg-ink" />
                                Unsaved changes
                            </span>
                        )}
                        <Button type="button" variant="outline" size="sm" onClick={onClose}>
                            Cancel
                        </Button>
                        {!readOnly && (
                            <Button type="submit" size="sm">
                                Save notification
                            </Button>
                        )}
                    </div>
                </div>
            </form>
        </div>
    );
}
