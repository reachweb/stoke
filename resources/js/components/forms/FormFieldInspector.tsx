import * as React from 'react';
import { ChevronDown, ChevronRight, Code2, Layers, Plus, X } from 'lucide-react';
import { toast } from 'sonner';
import { FieldTypeIcon } from '@/components/fields/FieldTypeIcon';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Switch } from '@/components/ui/switch';
import {
    parseConditionToRows,
    serializeSimpleConditionRow,
    type SimpleConditionOp,
} from '@/lib/conditionExpr';
import { cn } from '@/lib/utils';
import type { ValidationRuleDef } from '@/types/blueprint';
import {
    isPresentationFieldEntry,
    type FormInlineFieldDto,
    type PresentationFieldEntryDto,
} from '@/types/forms';
import {
    isImportFieldEntry,
    type EditableFieldImportEntry,
} from '@/types/schemaBuilder';

export type BuilderInspectorItem =
    | FormInlineFieldDto
    | PresentationFieldEntryDto
    | EditableFieldImportEntry;

export interface FormFieldInspectorProps {
    item: BuilderInspectorItem | null;
    allFields: FormInlineFieldDto[];
    onChange: (updated: BuilderInspectorItem) => void;
    onClose: () => void;
    onOpenPreviewDrawer: () => void;
    readOnly?: boolean;
}

const QUICK_WIDTHS = [25, 50, 100] as const;

const COMMON_RULES = [
    'email',
    'url',
    'phone',
    'accepted',
    'min_length:2',
    'max_length:500',
    'min:0',
    'max:100',
    'regex:^[A-Z]+$',
] as const;

const FLAG_RULES = new Set(['required', 'accepted', 'email', 'phone', 'url']);
const NUMERIC_RULES = new Set(['min_length', 'max_length', 'min', 'max', 'min_items', 'max_items']);

function parseRuleChipLabel(rule: ValidationRuleDef): string {
    if (typeof rule === 'string') return rule;
    const rec = rule as Record<string, unknown>;
    const name = String(rec.rule ?? '');
    if (rec.value !== undefined) return `${name}:${String(rec.value)}`;
    if (typeof rec.pattern === 'string') return `${name}:${rec.pattern}`;
    if (Array.isArray(rec.values)) return `${name}:${rec.values.map(String).join(',')}`;
    if (Array.isArray(rec.types)) return `${name}:${rec.types.map(String).join(',')}`;
    return name;
}

function extractEditableOptions(raw: unknown): string[] {
    if (Array.isArray(raw)) {
        return raw.map((o) =>
            typeof o === 'string'
                ? o
                : typeof o === 'object' && o !== null
                  ? String(
                        (o as Record<string, unknown>).value ??
                            (o as Record<string, unknown>).label ??
                            '',
                    )
                  : String(o),
        );
    }
    if (raw && typeof raw === 'object') {
        return Object.entries(raw as Record<string, unknown>).map(([k, v]) =>
            typeof v === 'string' && v.trim() ? v : k,
        );
    }
    return [];
}

function inspectorItemIdentity(item: BuilderInspectorItem | null): string {
    if (!item) return 'none';
    if (isPresentationFieldEntry(item)) return `pres:${item.id ?? item.presentation}`;
    if (isImportFieldEntry(item)) return `import:${item.import}:${item.prefix ?? ''}`;
    return `field:${item.handle}`;
}

/**
 * Right 336px field inspector matching Paraframe `F4` (light) & `F5` (dark).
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

    const itemKey = inspectorItemIdentity(item);

    React.useEffect(() => {
        if (item && !isPresentationFieldEntry(item) && !isImportFieldEntry(item)) {
            setCondOpen(Boolean(item.show_when));
        } else {
            setCondOpen(false);
        }
    }, [itemKey]);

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

    if (isImportFieldEntry(item)) {
        return (
            <aside
                aria-label="Fieldset import inspector"
                className="flex w-[336px] shrink-0 flex-col border-l border-border bg-surface"
            >
                <div className="flex h-12 shrink-0 items-center justify-between border-b border-border px-4">
                    <div className="flex min-w-0 items-center gap-2">
                        <Layers className="h-4 w-4 shrink-0 text-ink-muted" aria-hidden="true" />
                        <span className="truncate text-[13px] font-semibold text-ink">
                            {item.import}
                        </span>
                        <span className="shrink-0 text-[12px] text-ink-muted">fieldset</span>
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
                    <div className="space-y-1.5">
                        <Label htmlFor="insp-import-prefix">Handle prefix (optional)</Label>
                        <Input
                            id="insp-import-prefix"
                            disabled={readOnly}
                            value={item.prefix ?? ''}
                            onChange={(e) =>
                                onChange({
                                    ...item,
                                    prefix: e.target.value.trim() || undefined,
                                })
                            }
                            placeholder="e.g. billing_"
                            className="font-mono text-[12.5px]"
                        />
                        <p className="text-xs text-ink-muted">
                            Imported from reusable fieldset{' '}
                            <code className="font-mono">{item.import}</code>.
                        </p>
                    </div>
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
                    {item.presentation !== 'divider' && item.presentation !== 'spacer' && (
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
    const parsedCondResult = parseConditionToRows(item.show_when);
    const parsedCond = parsedCondResult.rows[0] ?? null;
    const hasComplexCond =
        parsedCondResult.preservedComplex || parsedCondResult.rows.length > 1;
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
        const colonIdx = trimmed.indexOf(':');
        const ruleName = (colonIdx >= 0 ? trimmed.slice(0, colonIdx) : trimmed)
            .trim()
            .toLowerCase();
        const argRaw = colonIdx >= 0 ? trimmed.slice(colonIdx + 1).trim() : undefined;

        let nextRule: ValidationRuleDef | null = null;
        if (FLAG_RULES.has(ruleName)) {
            nextRule = { rule: ruleName } as ValidationRuleDef;
        } else if (NUMERIC_RULES.has(ruleName)) {
            if (!argRaw || Number.isNaN(Number(argRaw)) || !Number.isFinite(Number(argRaw))) {
                toast.error(`Rule "${ruleName}" requires a numeric value (e.g. ${ruleName}:10).`);
                return;
            }
            nextRule = { rule: ruleName, value: Number(argRaw) } as ValidationRuleDef;
        } else if (ruleName === 'regex') {
            if (!argRaw) {
                toast.error('Rule "regex" requires a pattern (e.g. regex:^[A-Z]+$).');
                return;
            }
            nextRule = { rule: 'regex', pattern: argRaw };
        } else {
            toast.error(
                `Unknown validation rule "${ruleName}". Try email, url, phone, accepted, min_length:N, max_length:N, min:N, max:N, or regex:PATTERN.`,
            );
            return;
        }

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

    const optionsList = extractEditableOptions(cfg.options);
    const consentValue =
        typeof cfg.consent_markdown === 'string'
            ? cfg.consent_markdown
            : typeof cfg.consent_text === 'string'
              ? cfg.consent_text
              : '';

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
                    <span className="shrink-0 text-[12px] text-ink-muted">{item.type} field</span>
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
                                handle: e.target.value.toLowerCase().replace(/[^a-z0-9_]/g, '_'),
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

                {/* Consent checkbox copy (`consent_markdown` canonical key) */}
                {item.type === 'toggle' && (
                    <div className="space-y-1.5">
                        <Label htmlFor="insp-consent-text">Checkbox text</Label>
                        <Input
                            id="insp-consent-text"
                            disabled={readOnly}
                            value={consentValue}
                            onChange={(e) => {
                                const nextCfg = { ...cfg };
                                delete nextCfg.consent_text;
                                onChange({
                                    ...item,
                                    config: {
                                        ...nextCfg,
                                        display: 'consent',
                                        consent_markdown: e.target.value,
                                    },
                                });
                            }}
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
                                <option value="private">
                                    Private storage (attached to submission)
                                </option>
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
                            {hasComplexCond ? (
                                <div className="flex items-center justify-between gap-2 text-xs text-ink-secondary">
                                    <span>
                                        Custom YAML condition preserved. Edit in YAML or clear to
                                        replace with a simple rule.
                                    </span>
                                    {!readOnly && (
                                        <Button
                                            type="button"
                                            variant="outline"
                                            size="sm"
                                            className="h-7 text-xs"
                                            onClick={() =>
                                                onChange({ ...item, show_when: null })
                                            }
                                        >
                                            Clear
                                        </Button>
                                    )}
                                </div>
                            ) : otherFields.length === 0 ? (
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
                                                        ? serializeSimpleConditionRow({
                                                              field: f,
                                                              operator:
                                                                  parsedCond?.operator ?? 'equals',
                                                              value: parsedCond?.value ?? '',
                                                          })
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
                                                        show_when: serializeSimpleConditionRow({
                                                            field: parsedCond.field,
                                                            operator: e.target
                                                                .value as SimpleConditionOp,
                                                            value: parsedCond.value,
                                                        }),
                                                    })
                                                }
                                                className="h-8 rounded border border-border bg-surface px-2 text-xs text-ink"
                                            >
                                                <option value="equals">equals</option>
                                                <option value="not_equals">not equals</option>
                                                <option value="in">in list</option>
                                                <option value="truthy">is set</option>
                                                <option value="falsy">is empty</option>
                                            </select>
                                            {parsedCond.operator !== 'truthy' &&
                                                parsedCond.operator !== 'falsy' && (
                                                    <Input
                                                        disabled={readOnly}
                                                        value={parsedCond.value}
                                                        onChange={(e) =>
                                                            onChange({
                                                                ...item,
                                                                show_when:
                                                                    serializeSimpleConditionRow({
                                                                        field: parsedCond.field,
                                                                        operator:
                                                                            parsedCond.operator,
                                                                        value: e.target.value,
                                                                    }),
                                                            })
                                                        }
                                                        placeholder={
                                                            parsedCond.operator === 'in'
                                                                ? 'a, b'
                                                                : 'Value'
                                                        }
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
