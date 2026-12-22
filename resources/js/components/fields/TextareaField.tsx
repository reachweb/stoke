import * as React from 'react';
import { FieldWrapper } from '@/components/fields/FieldWrapper';
import type { FieldComponentProps } from '@/components/fields/types';
import { Textarea } from '@/components/ui/textarea';
import { cn } from '@/lib/utils';

function getMaxLength(field: FieldComponentProps['field']): number | undefined {
    const rule = field.validate?.find(
        (r): r is { rule: 'max_length'; value: number } => r.rule === 'max_length',
    );
    if (rule) return rule.value;
    const cfgVal = field.config?.max_length;
    return typeof cfgVal === 'number' && cfgVal > 0 ? cfgVal : undefined;
}

/**
 * `textarea` fieldtype component (`T4.7`): auto-growing multiline textarea with live
 * character counter (matching `frame:f5i469orqq` Meta description & `frame:0p7l0g5tgw` Author Bio).
 */
export function TextareaField({
    field,
    name,
    id,
    value,
    onChange,
    onBlur,
    error,
    disabled,
}: FieldComponentProps<string | null | undefined>) {
    const strVal = typeof value === 'string' ? value : '';
    const ref = React.useRef<HTMLTextAreaElement | null>(null);
    const maxLength = getMaxLength(field);
    const placeholder =
        typeof field.config?.placeholder === 'string' ? field.config.placeholder : undefined;
    const rows =
        typeof field.config?.rows === 'number' && field.config.rows >= 2
            ? field.config.rows
            : 3;

    React.useEffect(() => {
        const el = ref.current;
        if (!el) return;
        el.style.height = 'auto';
        if (el.scrollHeight > 0) {
            el.style.height = `${Math.max(el.scrollHeight, rows * 24)}px`;
        }
    }, [strVal, rows]);

    const charCount = strVal.length;
    const overLimit = maxLength !== undefined && charCount > maxLength;
    const nearLimit = maxLength !== undefined && charCount >= Math.floor(maxLength * 0.9);

    const headerMeta =
        maxLength !== undefined ? (
            <span
                className={cn(
                    overLimit
                        ? 'font-semibold text-danger'
                        : nearLimit
                          ? 'font-medium text-draft'
                          : 'text-ink-muted',
                )}
            >
                {charCount} / {maxLength}
            </span>
        ) : undefined;

    return (
        <FieldWrapper
            id={id}
            name={name}
            label={field.display}
            handle={field.handle}
            fieldType={field.type}
            required={field.required}
            instructions={field.instructions}
            error={error}
            headerMeta={headerMeta}
        >
            <Textarea
                ref={ref}
                id={id}
                name={name}
                rows={rows}
                value={strVal}
                onChange={(e) => onChange(e.target.value)}
                onBlur={onBlur}
                placeholder={placeholder}
                disabled={disabled}
                aria-invalid={Boolean(error)}
                aria-describedby={error ? `${id}-error` : field.instructions ? `${id}-help` : undefined}
                className="resize-y leading-relaxed"
            />
        </FieldWrapper>
    );
}
