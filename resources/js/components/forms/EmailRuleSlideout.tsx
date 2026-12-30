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
import { FormSlideout } from '@/components/forms/FormSlideout';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { SheetTitle } from '@/components/ui/sheet';
import { Switch } from '@/components/ui/switch';
import { Textarea } from '@/components/ui/textarea';
import {
    parseConditionToRows,
    serializeConditionRows,
    type SimpleConditionOp,
    type SimpleConditionRow,
} from '@/lib/conditionExpr';
import { cn } from '@/lib/utils';
import type { ConditionExpr } from '@/types/blueprint';
import type {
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
    onSave: (rule: FormEmailRuleDto) => Promise<boolean> | void;
    onTest?: (rule: FormEmailRuleDto) => Promise<void>;
    readOnly?: boolean;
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
    const [condRows, setCondRows] = React.useState<SimpleConditionRow[]>([]);
    const [preservedComplexCond, setPreservedComplexCond] =
        React.useState<ConditionExpr | null>(null);
    const [dirty, setDirty] = React.useState(false);
    const [saving, setSaving] = React.useState(false);
    const [testing, setTesting] = React.useState(false);

    React.useEffect(() => {
        if (open && rule) {
            setDraft({ ...rule, to: [...rule.to] });
            setToInput('');
            setCcOpen(Boolean((rule.cc?.length ?? 0) > 0 || (rule.bcc?.length ?? 0) > 0));
            setCcText((rule.cc ?? []).join(', '));
            setBccText((rule.bcc ?? []).join(', '));
            const parsed = parseConditionToRows(rule.send_when);
            setCondRows(parsed.rows);
            setPreservedComplexCond(parsed.preservedComplex ? (rule.send_when ?? null) : null);
            setCondOpen(parsed.rows.length > 0 || parsed.preservedComplex);
            setDirty(false);
        }
    }, [open, rule]);

    const patchDraft = (patch: Partial<FormEmailRuleDto>) => {
        setDraft((prev) => (prev ? { ...prev, ...patch } : prev));
        setDirty(true);
    };

    const addRecipient = (raw: string) => {
        if (!draft) return;
        const cleaned = raw.trim();
        if (!cleaned) return;
        if (!draft.to.includes(cleaned)) {
            patchDraft({ to: [...draft.to, cleaned] });
        }
        setToInput('');
    };

    const buildFinalRule = (): FormEmailRuleDto => {
        const current = draft!;
        const finalTo = [...current.to];
        if (toInput.trim() && !finalTo.includes(toInput.trim())) {
            finalTo.push(toInput.trim());
        }
        const splitCsv = (s: string) =>
            s
                .split(',')
                .map((x) => x.trim())
                .filter(Boolean);
        return {
            ...current,
            name: current.name.trim() || 'Email notification',
            to: finalTo,
            cc: splitCsv(ccText),
            bcc: splitCsv(bccText),
            reply_to: current.reply_to?.trim() || null,
            send_when: preservedComplexCond ?? serializeConditionRows(condRows),
        };
    };

    const handleSubmit = async (e: React.FormEvent) => {
        e.preventDefault();
        if (!draft || saving) return;
        setSaving(true);
        try {
            const ok = await onSave(buildFinalRule());
            if (ok !== false) {
                setDirty(false);
            }
        } finally {
            setSaving(false);
        }
    };

    const handleTestClick = async () => {
        if (!onTest || !draft || testing || saving || dirty) return;
        setTesting(true);
        try {
            await onTest(buildFinalRule());
        } finally {
            setTesting(false);
        }
    };

    const quickVars = fieldVariables.slice(0, 5);
    const title = isNew ? 'Add email notification' : 'Edit email notification';

    return (
        <FormSlideout
            open={open && Boolean(draft)}
            onClose={onClose}
            title={title}
            description="Configure recipients, subject, body mode, and conditional send rules."
            renderSrTitle={false}
            preventClose={saving}
        >
            {draft && (
                <form onSubmit={(e) => void handleSubmit(e)} className="flex h-full flex-col">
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
                        <SheetTitle className="mt-2 text-[17px] font-semibold tracking-[-0.01em] text-ink">
                            {title}
                        </SheetTitle>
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
                                <Label
                                    htmlFor="email-rule-enabled"
                                    className="text-xs text-ink-muted"
                                >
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
                                    onChange={(e) => {
                                        setToInput(e.target.value);
                                        setDirty(true);
                                    }}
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
                                    {preservedComplexCond ? (
                                        <div className="flex items-center justify-between gap-2 text-xs text-ink-secondary">
                                            <span>
                                                Custom YAML condition preserved. Edit in YAML or
                                                clear to use simple rules.
                                            </span>
                                            {!readOnly && (
                                                <Button
                                                    type="button"
                                                    variant="outline"
                                                    size="sm"
                                                    className="h-7 text-xs"
                                                    onClick={() => {
                                                        setPreservedComplexCond(null);
                                                        setDirty(true);
                                                    }}
                                                >
                                                    Clear
                                                </Button>
                                            )}
                                        </div>
                                    ) : (
                                        <>
                                            <div className="text-[12px] text-ink-muted">
                                                Match <span className="font-medium text-ink">all</span>{' '}
                                                of these conditions
                                            </div>
                                            {condRows.map((row, idx) => (
                                                <div key={idx} className="flex items-center gap-1.5">
                                                    <select
                                                        disabled={readOnly}
                                                        value={row.field}
                                                        onChange={(e) => {
                                                            const next = [...condRows];
                                                            next[idx] = {
                                                                ...row,
                                                                field: e.target.value,
                                                            };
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
                                                                operator: e.target
                                                                    .value as SimpleConditionOp,
                                                            };
                                                            setCondRows(next);
                                                            setDirty(true);
                                                        }}
                                                        className="h-8 rounded border border-border bg-surface px-2 text-xs text-ink"
                                                    >
                                                        <option value="equals">equals</option>
                                                        <option value="not_equals">not equals</option>
                                                        <option value="in">in list</option>
                                                        <option value="truthy">is set</option>
                                                        <option value="falsy">is empty</option>
                                                    </select>
                                                    {row.operator !== 'truthy' &&
                                                        row.operator !== 'falsy' && (
                                                            <Input
                                                                disabled={readOnly}
                                                                value={row.value}
                                                                onChange={(e) => {
                                                                    const next = [...condRows];
                                                                    next[idx] = {
                                                                        ...row,
                                                                        value: e.target.value,
                                                                    };
                                                                    setCondRows(next);
                                                                    setDirty(true);
                                                                }}
                                                                placeholder={
                                                                    row.operator === 'in'
                                                                        ? 'Partnerships, Press'
                                                                        : 'Partnerships'
                                                                }
                                                                className="h-8 flex-1 text-xs"
                                                            />
                                                        )}
                                                    <button
                                                        type="button"
                                                        disabled={readOnly}
                                                        onClick={() => {
                                                            setCondRows(
                                                                condRows.filter((_, i) => i !== idx),
                                                            );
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
                                                                field:
                                                                    fieldVariables[0]?.handle ?? '',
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
                                        </>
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
                                title={
                                    dirty ? 'Save changes before sending a test email' : undefined
                                }
                                onClick={() => void handleTestClick()}
                                disabled={testing || saving || dirty}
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
                                    Save notification
                                </Button>
                            )}
                        </div>
                    </div>
                </form>
            )}
        </FormSlideout>
    );
}
