import * as React from 'react';
import { ChevronDown, ChevronRight, Code2, Plus, X } from 'lucide-react';
import { FieldTypeIcon } from '@/components/fields/FieldTypeIcon';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Switch } from '@/components/ui/switch';
import { cn } from '@/lib/utils';
import type { ValidationRuleDef } from '@/types/blueprint';
import {
    isPresentationFieldEntry,
    type ConditionExprDto,
    type FormInlineFieldDto,
    type PresentationFieldEntryDto,
} from '@/types/forms';

export type BuilderInspectorItem = FormInlineFieldDto | PresentationFieldEntryDto;

export interface FormFieldInspectorProps {
    item: BuilderInspectorItem | null;
    allFields: FormInlineFieldDto[];
    onChange: (updated: BuilderInspectorItem) => void;
    onClose: () => void;
    onOpenPreviewDrawer: () => void;
    readOnly?: boolean;
}

const QUICK_WIDTHS = [25, 50, 100] as const;

const COMMON_RULES = ['email', 'url', 'phone', 'accepted', 'min_length', 'max_length', 'min', 'max'] as const;

function parseRuleChipLabel(rule: ValidationRuleDef): string {
    if (typeof rule === 'string') return rule;
    const rec = rule as Record<string, unknown>;
    const name = String(rec.rule ?? '');
    if (rec.value !== undefined) return `${name}:${String(rec.value)}`;
    return name;
}

function parseSimpleCondition(
    cond: ConditionExprDto | null | undefined,
): { field: string; operator: 'equals' | 'not_equals' | 'contains' | 'truthy' | 'empty'; value: string } | null {
    if (!cond || typeof cond !== 'object') return null;
    const rec = cond as Record<string, unknown>;
    if (typeof rec.field !== 'string') return null;
    if ('equals' in rec) {
        return { field: rec.field, operator: 'equals', value: String(rec.equals ?? '') };
    }
    if ('not_equals' in rec) {
        return { field: rec.field, operator: 'not_equals', value: String(rec.not_equals ?? '') };
    }
    if ('contains' in rec) {
        return { field: rec.field, operator: 'contains', value: String(rec.contains ?? '') };
    }
    if ('truthy' in rec) {
        return { field: rec.field, operator: 'truthy', value: '' };
    }
    if ('empty' in rec) {
        return { field: rec.field, operator: 'empty', value: '' };
    }
    return null;
}

function buildConditionExpr(
    field: string,
    operator: 'equals' | 'not_equals' | 'contains' | 'truthy' | 'empty',
    rawValue: string,
): ConditionExprDto | null {
    if (!field) return null;
    const coerced: unknown =
        rawValue === 'true' ? true : rawValue === 'false' ? false : rawValue;
    switch (operator) {
        case 'equals':
            return { field, equals: coerced };
        case 'not_equals':
            return { field, not_equals: coerced };
        case 'contains':
            return { field, contains: rawValue };
        case 'truthy':
            return { field, truthy: true };
        case 'empty':
            return { field, empty: true };
    }
}

/**
 * Right 336px field inspector matching Paraframe `F4` (light) & `F5` (dark):
 * - Header with FieldTypeIcon + Label + subtitle + close button
 * - Label, Handle, Width (`25`/`50`/`100`), Placeholder, Instructions, Required coral switch
 * - Validation rule chips + quick add
 * - Type-specific Easy Forms controls (options, display mode, file storage/limits, consent text)
 * - Collapsible `Conditional visibility` (`show_when`) builder
 * - Pinned bottom `<> View YAML / Schema` button
 */
export function FormFieldInspector({
    item,
    allFields,
    onChange,
    onClose,
    onOpenPreviewDrawer,
    readOnly = false,
}: FormFieldInspectorProps) {
    const [ruleInput, setRuleInput] = React.useState('');
    const [condOpen, setCondOpen] = React.useState(false);

    React.useEffect(() => {
        if (item && !isPresentationFieldEntry(item)) {
            setCondOpen(Boolean(item.show_when));
        } else {
            setCondOpen(false);
        }
    }, [item && !isPresentationFieldEntry(item) ? item.handle : item?.presentation]);

    const footer = (
        <div className="border-t border-border p-3">
            <Button
                type="button"
                variant="outline"
                onClick={onOpenPreviewDrawer}
                className="h-9 w-full justify-center gap-2 text-[12.5px] font-medium"
            >
                <Code2 className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />
                <span>View YAML / Schema</span>
            </Button>
        </div>
    );

    if (!item) {
        return (
            <aside
                aria-label="Field inspector"
                className="flex w-[336px] shrink-0 flex-col border-l border-border bg-surface"
            >
                <div className="flex flex-1 flex-col items-center justify-center px-6 text-center text-[13px] text-ink-muted">
                    Select a field on the canvas to configure its label, validation rules, and
                    conditional visibility.
                </div>
                {footer}
            </aside>
        );
    }

    if (isPresentationFieldEntry(item)) {
        return (
            <aside
                aria-label="Layout item inspector"
                className="flex w-[336px] shrink-0 flex-col border-l border-border bg-surface"
            >
                <div className="flex h-12 shrink-0 items-center justify-between border-b border-border px-4">
                    <div className="min-w-0">
                        <span className="text-[13px] font-semibold capitalize text-ink">
                            {item.presentation}
                        </span>
                        <span className="ml-1.5 text-[12px] text-ink-muted">Layout item</span>
                    </div>
                    <button
                        type="button"
                        onClick={onClose}
                        aria-label="Close inspector"
                        className="rounded p-1 text-ink-muted hover:bg-interactive-hover hover:text-ink"
                    >
                        <X className="h-4 w-4" />
                    </button>
                </div>

                <div className="flex-1 space-y-4 overflow-y-auto p-4">
                    {item.presentation !== 'divider' && (
                        <div className="space-y-1.5">
                            <Label htmlFor="pres-text">Text</Label>
                            <Input
                                id="pres-text"
                                disabled={readOnly}
                                value={item.text ?? ''}
                                onChange={(e) => onChange({ ...item, text: e.target.value })}
                            />
                        </div>
                    )}
                    {item.presentation === 'heading' && (
                        <div className="space-y-1.5">
                            <Label>Heading level</Label>
                            <div className="grid grid-cols-3 gap-1 rounded-md border border-border bg-subtle p-0.5">
                                {[2, 3, 4].map((lvl) => (
                                    <button
                                        key={lvl}
                                        type="button"
                                        disabled={readOnly}
                                        onClick={() => onChange({ ...item, level: lvl })}
                                        className={cn(
                                            'rounded py-1 text-xs font-medium',
                                            (item.level ?? 3) === lvl
                                                ? 'bg-surface text-ink shadow-xs'
                                                : 'text-ink-muted hover:text-ink',
                                        )}
                                    >
                                        H{lvl}
                                    </button>
                                ))}
                            </div>
                        </div>
                    )}
                </div>

                {footer}
            </aside>
        );
    }

    const cfg = item.config ?? {};
    const rules = item.validate ?? [];
    const width = item.width ?? 100;
    const parsedCond = parseSimpleCondition(item.show_when);
    const otherFields = allFields.filter((f) => f.handle !== item.handle);

    const updateConfig = (patch: Record<string, unknown>) => {
        onChange({
            ...item,
            config: { ...cfg, ...patch },
        });
    };

    const addValidationRule = (raw: string) => {
        const trimmed = raw.trim();
        if (!trimmed) return;
        const [ruleNameRaw, valPart] = trimmed.split(':');
        const ruleName = ruleNameRaw.trim() as ValidationRuleDef['rule'];
        const nextRule = (
            valPart !== undefined
                ? {
                      rule: ruleName,
                      value: Number.isNaN(Number(valPart)) ? valPart.trim() : Number(valPart),
                  }
                : { rule: ruleName }
        ) as ValidationRuleDef;
        onChange({
            ...item,
            validate: [...rules, nextRule],
        });
        setRuleInput('');
    };

    const removeValidationRule = (idx: number) => {
        onChange({
            ...item,
            validate: rules.filter((_, i) => i !== idx),
        });
    };

    const optionsList: string[] = Array.isArray(cfg.options)
        ? (cfg.options as unknown[]).map((o) =>
              typeof o === 'string'
                  ? o
                  : typeof o === 'object' && o !== null
                    ? String(
                          (o as Record<string, unknown>).value ??
                              (o as Record<string, unknown>).label ??
                              '',
                      )
                    : String(o),
          )
        : [];

    return (
        <aside
            aria-label="Field inspector"
            className="flex w-[336px] shrink-0 flex-col border-l border-border bg-surface"
        >
            {/* Header (`F4` & `F5`) */}
            <div className="flex h-12 shrink-0 items-center justify-between border-b border-border px-4">
                <div className="flex min-w-0 items-center gap-2">
                    <FieldTypeIcon
                        type={item.type}
                        className="h-4 w-4 shrink-0 text-signal-strong"
                    />
                    <span className="truncate text-[13px] font-semibold text-ink">
                        {item.display || item.handle}
                    </span>
                    <span className="shrink-0 text-[12px] text-ink-muted">
                        {item.type} field
                    </span>
                </div>
                <button
                    type="button"
                    onClick={onClose}
                    aria-label="Close inspector"
                    className="rounded p-1 text-ink-muted hover:bg-interactive-hover hover:text-ink"
                >
                    <X className="h-4 w-4" />
                </button>
            </div>

            <div className="flex-1 space-y-4 overflow-y-auto p-4">
                {/* Label */}
                <div className="space-y-1.5">
                    <Label htmlFor="insp-label">Label</Label>
                    <Input
                        id="insp-label"
                        disabled={readOnly}
                        value={item.display}
                        onChange={(e) => onChange({ ...item, display: e.target.value })}
                    />
                </div>

                {/* Handle */}
                <div className="space-y-1.5">
                    <Label htmlFor="insp-handle">Handle</Label>
                    <Input
                        id="insp-handle"
                        disabled={readOnly}
                        value={item.handle}
                        className="font-mono text-[12.5px]"
                        onChange={(e) =>
                            onChange({
                                ...item,
                                handle: e.target.value
                                    .toLowerCase()
                                    .replace(/[^a-z0-9_]/g, '_'),
                            })
                        }
                    />
                </div>

                {/* Width segmented control (`25` / `50` / `100` per F4/F5) */}
                <div className="space-y-1.5">
                    <Label>Width</Label>
                    <div className="grid grid-cols-3 gap-1 rounded-md border border-border bg-subtle p-0.5">
                        {QUICK_WIDTHS.map((w) => (
                            <button
                                key={w}
                                type="button"
                                disabled={readOnly}
                                onClick={() => onChange({ ...item, width: w })}
                                className={cn(
                                    'rounded py-1 font-mono text-[12px] font-medium transition-colors',
                                    width === w
                                        ? 'bg-surface text-ink shadow-xs'
                                        : 'text-ink-muted hover:text-ink-secondary',
                                )}
                            >
                                {w}
                            </button>
                        ))}
                    </div>
                </div>

                {/* Placeholder (for text / textarea / number / select) */}
                {(item.type === 'text' ||
                    item.type === 'textarea' ||
                    item.type === 'number' ||
                    item.type === 'select') && (
                    <div className="space-y-1.5">
                        <Label htmlFor="insp-placeholder">Placeholder</Label>
                        <Input
                            id="insp-placeholder"
                            disabled={readOnly}
                            value={typeof cfg.placeholder === 'string' ? cfg.placeholder : ''}
                            onChange={(e) => updateConfig({ placeholder: e.target.value })}
                        />
                    </div>
                )}

                {/* Consent checkbox copy */}
                {item.type === 'toggle' && (
                    <div className="space-y-1.5">
                        <Label htmlFor="insp-consent-text">Checkbox text</Label>
                        <Input
                            id="insp-consent-text"
                            disabled={readOnly}
                            value={typeof cfg.consent_text === 'string' ? cfg.consent_text : ''}
                            onChange={(e) => updateConfig({ consent_text: e.target.value })}
                            placeholder="I agree to the privacy policy."
                        />
                    </div>
                )}

                {/* Instructions */}
                <div className="space-y-1.5">
                    <Label htmlFor="insp-instructions">Instructions</Label>
                    <Input
                        id="insp-instructions"
                        disabled={readOnly}
                        value={item.instructions ?? ''}
                        onChange={(e) =>
                            onChange({
                                ...item,
                                instructions: e.target.value || null,
                            })
                        }
                        placeholder="Short help shown below the input"
                    />
                </div>

                {/* Options editor for select / checkboxes */}
                {(item.type === 'select' || item.type === 'checkboxes') && (
                    <div className="space-y-2 border-t border-border pt-3">
                        {item.type === 'select' && (
                            <div className="space-y-1.5">
                                <Label>Display style</Label>
                                <div className="grid grid-cols-2 gap-1 rounded-md border border-border bg-subtle p-0.5">
                                    {(['dropdown', 'radio'] as const).map((mode) => (
                                        <button
                                            key={mode}
                                            type="button"
                                            disabled={readOnly}
                                            onClick={() => updateConfig({ display: mode })}
                                            className={cn(
                                                'rounded py-1 text-xs font-medium capitalize',
                                                (cfg.display ?? 'dropdown') === mode
                                                    ? 'bg-surface text-ink shadow-xs'
                                                    : 'text-ink-muted hover:text-ink',
                                            )}
                                        >
                                            {mode}
                                        </button>
                                    ))}
                                </div>
                            </div>
                        )}

                        <div className="flex items-center justify-between">
                            <Label>Choices</Label>
                            <button
                                type="button"
                                disabled={readOnly}
                                onClick={() =>
                                    updateConfig({
                                        options: [
                                            ...optionsList,
                                            `Option ${optionsList.length + 1}`,
                                        ],
                                    })
                                }
                                className="inline-flex items-center gap-1 text-xs font-medium text-ink-secondary hover:text-ink"
                            >
                                <Plus className="h-3 w-3" /> Add
                            </button>
                        </div>
                        <div className="space-y-1.5">
                            {optionsList.map((opt, idx) => (
                                <div key={idx} className="flex items-center gap-1.5">
                                    <Input
                                        disabled={readOnly}
                                        value={opt}
                                        className="h-8 text-[12.5px]"
                                        onChange={(e) => {
                                            const next = [...optionsList];
                                            next[idx] = e.target.value;
                                            updateConfig({ options: next });
                                        }}
                                    />
                                    <button
                                        type="button"
                                        disabled={readOnly}
                                        onClick={() =>
                                            updateConfig({
                                                options: optionsList.filter((_, i) => i !== idx),
                                            })
                                        }
                                        aria-label={`Remove option ${opt}`}
                                        className="grid h-8 w-8 shrink-0 place-items-center rounded text-ink-muted hover:bg-subtle hover:text-danger"
                                    >
                                        <X className="h-3.5 w-3.5" />
                                    </button>
                                </div>
                            ))}
                        </div>
                    </div>
                )}

                {/* File upload settings */}
                {item.type === 'file' && (
                    <div className="space-y-2.5 border-t border-border pt-3">
                        <div className="grid grid-cols-2 gap-2">
                            <div className="space-y-1">
                                <Label htmlFor="insp-max-files">Max files</Label>
                                <Input
                                    id="insp-max-files"
                                    type="number"
                                    min={1}
                                    max={20}
                                    disabled={readOnly}
                                    value={Number(cfg.max_files ?? 1)}
                                    onChange={(e) =>
                                        updateConfig({
                                            max_files: Math.max(1, Number(e.target.value) || 1),
                                        })
                                    }
                                />
                            </div>
                            <div className="space-y-1">
                                <Label htmlFor="insp-max-mb">Max MB</Label>
                                <Input
                                    id="insp-max-mb"
                                    type="number"
                                    min={1}
                                    max={50}
                                    disabled={readOnly}
                                    value={Number(cfg.max_size_mb ?? 10)}
                                    onChange={(e) =>
                                        updateConfig({
                                            max_size_mb: Math.max(1, Number(e.target.value) || 10),
                                        })
                                    }
                                />
                            </div>
                        </div>
                        <div className="space-y-1">
                            <Label htmlFor="insp-storage-mode">Storage mode</Label>
                            <select
                                id="insp-storage-mode"
                                disabled={readOnly}
                                value={String(cfg.storage_mode ?? 'private')}
                                onChange={(e) => updateConfig({ storage_mode: e.target.value })}
                                className="h-9 w-full rounded-md border border-border bg-surface px-2.5 text-[13px] text-ink"
                            >
                                <option value="private">Private storage (attached to submission)</option>
                                <option value="ephemeral_email_only">
                                    Ephemeral email-only (auto-deleted after send)
                                </option>
                            </select>
                        </div>
                    </div>
                )}

                {/* Required switch (`F4` & `F5`: coral when on) */}
                <div className="flex items-center justify-between pt-1">
                    <Label htmlFor="insp-required" className="text-[13px] font-medium">
                        Required
                    </Label>
                    <Switch
                        id="insp-required"
                        disabled={readOnly}
                        checked={Boolean(item.required)}
                        onCheckedChange={(checked) => onChange({ ...item, required: checked })}
                        className="data-[state=checked]:bg-signal"
                    />
                </div>

                {/* Validation rule chips (`F4` & `F5`) */}
                <div className="space-y-1.5">
                    <Label htmlFor="insp-validation">Validation</Label>
                    <div className="flex flex-wrap items-center gap-1.5 rounded-md border border-border bg-surface p-1.5 dark:bg-subtle">
                        {rules.map((rule, idx) => (
                            <span
                                key={idx}
                                className="inline-flex items-center gap-1 rounded bg-subtle px-2 py-0.5 font-mono text-[11.5px] text-ink dark:bg-surface"
                            >
                                <span>{parseRuleChipLabel(rule)}</span>
                                {!readOnly && (
                                    <button
                                        type="button"
                                        onClick={() => removeValidationRule(idx)}
                                        aria-label={`Remove ${parseRuleChipLabel(rule)}`}
                                        className="text-ink-muted hover:text-ink"
                                    >
                                        <X className="h-3 w-3" />
                                    </button>
                                )}
                            </span>
                        ))}
                        <input
                            id="insp-validation"
                            list="stoke-form-validation-rules"
                            disabled={readOnly}
                            value={ruleInput}
                            onChange={(e) => setRuleInput(e.target.value)}
                            onKeyDown={(e) => {
                                if (e.key === 'Enter') {
                                    e.preventDefault();
                                    addValidationRule(ruleInput);
                                }
                            }}
                            placeholder="Add a rule"
                            className="min-w-[90px] flex-1 bg-transparent px-1 py-0.5 text-[12.5px] text-ink outline-none placeholder:text-ink-muted"
                        />
                        <datalist id="stoke-form-validation-rules">
                            {COMMON_RULES.map((r) => (
                                <option key={r} value={r} />
                            ))}
                        </datalist>
                    </div>
                </div>

                {/* Collapsible Conditional visibility (`show_when`) */}
                <div className="border-t border-border pt-3">
                    <button
                        type="button"
                        onClick={() => setCondOpen((prev) => !prev)}
                        className="flex w-full items-center justify-between text-left text-[13px] font-medium text-ink"
                    >
                        <span className="inline-flex items-center gap-1.5">
                            {condOpen ? (
                                <ChevronDown className="h-3.5 w-3.5 text-ink-muted" />
                            ) : (
                                <ChevronRight className="h-3.5 w-3.5 text-ink-muted" />
                            )}
                            <span>Conditional visibility</span>
                        </span>
                        <span className="font-mono text-[11.5px] font-normal text-ink-muted">
                            show_when
                        </span>
                    </button>

                    {condOpen && (
                        <div className="mt-2.5 space-y-2 rounded-lg border border-border bg-subtle/50 p-2.5">
                            {otherFields.length === 0 ? (
                                <p className="text-xs text-ink-muted">
                                    Add another field first to define a visibility condition.
                                </p>
                            ) : (
                                <>
                                    <div className="space-y-1">
                                        <Label className="text-[11.5px] text-ink-muted">
                                            Show when field
                                        </Label>
                                        <select
                                            disabled={readOnly}
                                            value={parsedCond?.field ?? ''}
                                            onChange={(e) => {
                                                const f = e.target.value;
                                                onChange({
                                                    ...item,
                                                    show_when: f
                                                        ? buildConditionExpr(
                                                              f,
                                                              parsedCond?.operator ?? 'equals',
                                                              parsedCond?.value ?? '',
                                                          )
                                                        : null,
                                                });
                                            }}
                                            className="h-8 w-full rounded border border-border bg-surface px-2 text-xs text-ink"
                                        >
                                            <option value="">Always visible</option>
                                            {otherFields.map((f) => (
                                                <option key={f.handle} value={f.handle}>
                                                    {f.display || f.handle} ({f.handle})
                                                </option>
                                            ))}
                                        </select>
                                    </div>
                                    {parsedCond && (
                                        <div className="grid grid-cols-2 gap-1.5">
                                            <select
                                                disabled={readOnly}
                                                value={parsedCond.operator}
                                                onChange={(e) =>
                                                    onChange({
                                                        ...item,
                                                        show_when: buildConditionExpr(
                                                            parsedCond.field,
                                                            e.target.value as typeof parsedCond.operator,
                                                            parsedCond.value,
                                                        ),
                                                    })
                                                }
                                                className="h-8 rounded border border-border bg-surface px-2 text-xs text-ink"
                                            >
                                                <option value="equals">equals</option>
                                                <option value="not_equals">not equals</option>
                                                <option value="contains">contains</option>
                                                <option value="truthy">is checked</option>
                                                <option value="empty">is empty</option>
                                            </select>
                                            {parsedCond.operator !== 'truthy' &&
                                                parsedCond.operator !== 'empty' && (
                                                    <Input
                                                        disabled={readOnly}
                                                        value={parsedCond.value}
                                                        onChange={(e) =>
                                                            onChange({
                                                                ...item,
                                                                show_when: buildConditionExpr(
                                                                    parsedCond.field,
                                                                    parsedCond.operator,
                                                                    e.target.value,
                                                                ),
                                                            })
                                                        }
                                                        placeholder="Value"
                                                        className="h-8 text-xs"
                                                    />
                                                )}
                                        </div>
                                    )}
                                </>
                            )}
                        </div>
                    )}
                </div>
            </div>

            {footer}
        </aside>
    );
}
