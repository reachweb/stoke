import * as React from 'react';
import { FieldWrapper } from '@/components/fields/FieldWrapper';
import { normalizeFieldOptions } from '@/components/fields/SelectField';
import type { FieldComponentProps } from '@/components/fields/types';
import { Checkbox } from '@/components/ui/checkbox';
import { cn } from '@/lib/utils';

/**
 * `checkboxes` fieldtype component (`T4.7`): accessible checkbox group supporting both
 * stacked and `config.inline: true` layouts.
 */
export function CheckboxesField({
    field,
    name,
    id,
    value,
    onChange,
    onBlur,
    error,
    disabled,
}: FieldComponentProps<string[] | null | undefined>) {
    const options = React.useMemo(() => normalizeFieldOptions(field.config), [field.config]);
    const inline = Boolean(field.config?.inline);
    const selected = React.useMemo(
        () => (Array.isArray(value) ? value.filter((v): v is string => typeof v === 'string') : []),
        [value],
    );

    const toggleOption = (optValue: string, checked: boolean) => {
        const next = checked
            ? selected.includes(optValue)
                ? selected
                : [...selected, optValue]
            : selected.filter((item) => item !== optValue);
        onChange(next);
        onBlur?.();
    };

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
        >
            <div
                id={id}
                role="group"
                aria-label={field.display}
                className={cn(
                    'rounded-sm border bg-surface p-3',
                    error ? 'border-danger ring-3 ring-danger/15' : 'border-border',
                    inline ? 'flex flex-wrap items-center gap-x-5 gap-y-2.5' : 'space-y-2.5',
                )}
            >
                {options.length > 0 ? (
                    options.map((opt) => {
                        const checked = selected.includes(opt.value);
                        const itemId = `${id}-${opt.value}`;
                        return (
                            <label
                                key={opt.value}
                                htmlFor={itemId}
                                className={cn(
                                    'flex items-center gap-2 text-sm text-ink select-none',
                                    disabled ? 'cursor-not-allowed opacity-50' : 'cursor-pointer',
                                )}
                            >
                                <Checkbox
                                    id={itemId}
                                    checked={checked}
                                    disabled={disabled}
                                    onCheckedChange={(c) => toggleOption(opt.value, Boolean(c))}
                                />
                                <span>{opt.label}</span>
                            </label>
                        );
                    })
                ) : (
                    <span className="text-xs text-ink-muted">No options configured.</span>
                )}
            </div>
        </FieldWrapper>
    );
}
