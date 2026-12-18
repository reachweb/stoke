import { Image as ImageIcon, X } from 'lucide-react';
import { AesopField } from '@/components/fields/AesopField';
import { CheckboxesField } from '@/components/fields/CheckboxesField';
import { CodeField } from '@/components/fields/CodeField';
import { ColorField } from '@/components/fields/ColorField';
import { DateField } from '@/components/fields/DateField';
import { EntriesRelationField } from '@/components/fields/EntriesRelationField';
import { FieldWrapper } from '@/components/fields/FieldWrapper';
import { GroupField } from '@/components/fields/GroupField';
import { LinkField } from '@/components/fields/LinkField';
import { MarkdownField } from '@/components/fields/MarkdownField';
import { NumberField } from '@/components/fields/NumberField';
import { ReplicatorField } from '@/components/fields/ReplicatorField';
import { SelectField } from '@/components/fields/SelectField';
import { SlugField } from '@/components/fields/SlugField';
import { TermsRelationField } from '@/components/fields/TermsRelationField';
import { TextareaField } from '@/components/fields/TextareaField';
import { TextField } from '@/components/fields/TextField';
import { ToggleField } from '@/components/fields/ToggleField';
import type { FieldComponentProps } from '@/components/fields/types';
import { Input } from '@/components/ui/input';
import type { AesopNode } from '@/lib/aesopCodec';
import type { LinkFieldValue, ReplicatorBlockValue } from '@/types/blueprint';

/**
 * Maps Stoke Blueprint `width` percentages (`25 | 33 | 50 | 66 | 75 | 100`) to a
 * responsive 12-column Tailwind grid span (`T4.6`).
 */
export function gridSpanClassForWidth(width?: number): string {
    switch (width) {
        case 25:
            return 'col-span-12 md:col-span-3';
        case 33:
            return 'col-span-12 md:col-span-4';
        case 50:
            return 'col-span-12 md:col-span-6';
        case 66:
            return 'col-span-12 md:col-span-8';
        case 75:
            return 'col-span-12 md:col-span-9';
        default:
            return 'col-span-12';
    }
}

function AssetFieldStub({
    field,
    name,
    id,
    value,
    onChange,
    onBlur,
    error,
    disabled,
}: FieldComponentProps<unknown>) {
    const firstPath =
        typeof value === 'string'
            ? value
            : Array.isArray(value) && typeof value[0] === 'string'
              ? value[0]
              : '';
    const fileName = firstPath ? firstPath.split('/').pop() ?? firstPath : '';
    const dimensionsHint =
        typeof field.config?.dimensions === 'string' ? field.config.dimensions : undefined;

    return (
        <FieldWrapper
            id={id}
            name={name}
            label={field.display}
            handle={field.handle}
            required={field.required}
            instructions={field.instructions}
            error={error}
            headerMeta={dimensionsHint ? <span>{dimensionsHint}</span> : undefined}
        >
            {firstPath ? (
                <div className="flex items-center gap-3 rounded-md border border-border bg-surface p-2.5 shadow-sm">
                    <div className="grid h-12 w-16 shrink-0 place-items-center rounded-sm border border-border bg-subtle text-ink-muted">
                        <ImageIcon className="h-4 w-4" strokeWidth={1.75} aria-hidden="true" />
                    </div>
                    <div className="min-w-0 flex-1">
                        <div className="truncate text-[13px] font-medium text-ink">
                            {fileName}
                        </div>
                        <div className="truncate font-mono text-[11px] text-ink-muted">
                            {firstPath}
                        </div>
                    </div>
                    {!disabled && (
                        <button
                            type="button"
                            onClick={() => onChange(field.isMultiple ? [] : null)}
                            aria-label={`Remove ${field.display}`}
                            className="inline-flex h-8 w-8 shrink-0 items-center justify-center rounded-sm text-ink-muted transition-colors hover:bg-subtle hover:text-ink cursor-pointer"
                        >
                            <X className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />
                        </button>
                    )}
                </div>
            ) : (
                <Input
                    id={id}
                    name={name}
                    value={firstPath}
                    onChange={(e) => {
                        const raw = e.target.value;
                        if (field.isMultiple) {
                            onChange(raw.trim() ? [raw] : []);
                        } else {
                            onChange(raw.trim() ? raw : null);
                        }
                    }}
                    onBlur={onBlur}
                    disabled={disabled}
                    placeholder="assets/social/og-image.png"
                    aria-invalid={Boolean(error)}
                    className="font-mono text-xs"
                />
            )}
        </FieldWrapper>
    );
}

/**
 * Dynamic FieldRenderer (`T4.6`, `T4.7`, `T4.8`, `T4.9`) dispatching Stoke's Blueprint `FieldType`
 * to its corresponding React control.
 */
export function FieldRenderer(props: FieldComponentProps<unknown>) {
    const { field } = props;

    switch (field.type) {
        case 'text':
            return <TextField {...(props as FieldComponentProps<string | null | undefined>)} />;
        case 'textarea':
            return <TextareaField {...(props as FieldComponentProps<string | null | undefined>)} />;
        case 'markdown':
            return <MarkdownField {...(props as FieldComponentProps<string | null | undefined>)} />;
        case 'slug':
            return <SlugField {...(props as FieldComponentProps<string | null | undefined>)} />;
        case 'number':
            return (
                <NumberField
                    {...(props as FieldComponentProps<number | string | null | undefined>)}
                />
            );
        case 'toggle':
            return <ToggleField {...(props as FieldComponentProps<boolean | null | undefined>)} />;
        case 'select':
            return (
                <SelectField
                    {...(props as FieldComponentProps<string | string[] | null | undefined>)}
                />
            );
        case 'checkboxes':
            return (
                <CheckboxesField
                    {...(props as FieldComponentProps<string[] | null | undefined>)}
                />
            );
        case 'date':
            return <DateField {...(props as FieldComponentProps<string | null | undefined>)} />;
        case 'link':
            return (
                <LinkField
                    {...(props as FieldComponentProps<LinkFieldValue | null | undefined>)}
                />
            );
        case 'code':
            return <CodeField {...(props as FieldComponentProps<string | null | undefined>)} />;
        case 'color':
            return <ColorField {...(props as FieldComponentProps<string | null | undefined>)} />;
        case 'group':
            return (
                <GroupField
                    {...(props as FieldComponentProps<Record<string, unknown> | null | undefined>)}
                />
            );
        case 'entries':
            return (
                <EntriesRelationField
                    {...(props as FieldComponentProps<string | string[] | null | undefined>)}
                />
            );
        case 'terms':
            return (
                <TermsRelationField
                    {...(props as FieldComponentProps<string | string[] | null | undefined>)}
                />
            );
        case 'asset':
            return <AssetFieldStub {...props} />;
        case 'aesop':
            return (
                <AesopField
                    {...(props as FieldComponentProps<AesopNode[] | string | null | undefined>)}
                />
            );
        case 'replicator':
            return (
                <ReplicatorField
                    {...(props as FieldComponentProps<ReplicatorBlockValue[] | null | undefined>)}
                />
            );
        default:
            return <TextField {...(props as FieldComponentProps<string | null | undefined>)} />;
    }
}
