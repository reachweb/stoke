import { FieldWrapper } from '@/components/fields/FieldWrapper';
import type { FieldComponentProps } from '@/components/fields/types';
import { Input } from '@/components/ui/input';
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
 * `text` fieldtype component (`T4.7`): single-line input with optional prepend/append addons
 * and live character counter against `max_length` (matching `frame:f5i469orqq`).
 */
export function TextField({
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
    const maxLength = getMaxLength(field);
    const placeholder =
        typeof field.config?.placeholder === 'string' ? field.config.placeholder : undefined;
    const prepend = typeof field.config?.prepend === 'string' ? field.config.prepend : undefined;
    const append = typeof field.config?.append === 'string' ? field.config.append : undefined;
    const isUrlOrEmail = Boolean(
        field.validate?.some((r) => r.rule === 'url' || r.rule === 'email'),
    );
    const isMono = Boolean(field.config?.monospace) || Boolean(field.validate?.some((r) => r.rule === 'url'));
    const inputType = field.validate?.some((r) => r.rule === 'email')
        ? 'email'
        : isUrlOrEmail
          ? 'text'
          : 'text';

    const charCount = strVal.length;
    const nearLimit = maxLength !== undefined && charCount >= Math.floor(maxLength * 0.9);
    const overLimit = maxLength !== undefined && charCount > maxLength;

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
        ) : !field.required && field.config?.show_optional !== false && isMono ? (
            <span>Optional</span>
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
            <div className="flex items-stretch">
                {prepend && (
                    <span className="inline-flex items-center rounded-l-sm border border-r-0 border-border-strong bg-subtle px-2.5 font-mono text-xs text-ink-muted">
                        {prepend}
                    </span>
                )}
                <Input
                    id={id}
                    name={name}
                    type={inputType}
                    value={strVal}
                    onChange={(e) => onChange(e.target.value)}
                    onBlur={onBlur}
                    placeholder={placeholder}
                    disabled={disabled}
                    aria-invalid={Boolean(error)}
                    aria-describedby={error ? `${id}-error` : field.instructions ? `${id}-help` : undefined}
                    className={cn(
                        isMono && 'font-mono text-[13px]',
                        prepend && 'rounded-l-none',
                        append && 'rounded-r-none',
                    )}
                />
                {append && (
                    <span className="inline-flex items-center rounded-r-sm border border-l-0 border-border-strong bg-subtle px-2.5 font-mono text-xs text-ink-muted">
                        {append}
                    </span>
                )}
            </div>
        </FieldWrapper>
    );
}
