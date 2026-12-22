import * as React from 'react';
import { Check, ChevronsUpDown, X } from 'lucide-react';
import { FieldWrapper } from '@/components/fields/FieldWrapper';
import type { FieldComponentProps } from '@/components/fields/types';
import {
    Command,
    CommandEmpty,
    CommandGroup,
    CommandInput,
    CommandItem,
    CommandList,
} from '@/components/ui/command';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import { cn } from '@/lib/utils';

export interface SelectOptionItem {
    value: string;
    label: string;
}

export function normalizeFieldOptions(config?: Record<string, unknown>): SelectOptionItem[] {
    const raw = config?.options;
    if (!raw) return [];
    if (Array.isArray(raw)) {
        return raw
            .map((item): SelectOptionItem | null => {
                if (typeof item === 'string') {
                    return { value: item, label: item };
                }
                if (item && typeof item === 'object') {
                    const obj = item as Record<string, unknown>;
                    const val = obj.value ?? obj.key;
                    const label = obj.label ?? obj.display ?? val;
                    if (typeof val === 'string') {
                        return { value: val, label: typeof label === 'string' ? label : val };
                    }
                }
                return null;
            })
            .filter((item): item is SelectOptionItem => item !== null);
    }
    if (typeof raw === 'object') {
        return Object.entries(raw as Record<string, unknown>).map(([k, v]) => ({
            value: k,
            label: typeof v === 'string' ? v : k,
        }));
    }
    return [];
}

/**
 * `select` fieldtype component (`T4.7`): searchable `cmdk` + Radix `Popover` combobox
 * (portaled via `StudioPortalContext`) supporting single-value and multi-tag chip modes.
 */
export function SelectField({
    field,
    name,
    id,
    value,
    onChange,
    onBlur,
    error,
    disabled,
}: FieldComponentProps<string | string[] | null | undefined>) {
    const [open, setOpen] = React.useState(false);
    const isMultiple = Boolean(field.isMultiple ?? field.config?.multiple);
    const options = React.useMemo(() => normalizeFieldOptions(field.config), [field.config]);
    const placeholder =
        typeof field.config?.placeholder === 'string'
            ? field.config.placeholder
            : isMultiple
              ? 'Select options…'
              : 'Select an option…';

    const selectedValues: string[] = React.useMemo(() => {
        if (isMultiple) {
            return Array.isArray(value) ? value.filter((v): v is string => typeof v === 'string') : [];
        }
        return typeof value === 'string' && value.length > 0 ? [value] : [];
    }, [isMultiple, value]);

    const labelFor = (val: string): string =>
        options.find((opt) => opt.value === val)?.label ?? val;

    const handleSelect = (optValue: string) => {
        if (isMultiple) {
            const exists = selectedValues.includes(optValue);
            const next = exists
                ? selectedValues.filter((v) => v !== optValue)
                : [...selectedValues, optValue];
            onChange(next);
        } else {
            if (!field.required && selectedValues[0] === optValue) {
                onChange(null);
            } else {
                onChange(optValue);
            }
            setOpen(false);
            onBlur?.();
        }
    };

    const removeMultiValue = (optValue: string) => {
        if (disabled) return;
        onChange(selectedValues.filter((v) => v !== optValue));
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
            <Popover open={open} onOpenChange={setOpen}>
                <PopoverTrigger asChild>
                    <button
                        id={id}
                        type="button"
                        role="combobox"
                        aria-expanded={open}
                        aria-invalid={Boolean(error)}
                        disabled={disabled}
                        className={cn(
                            'flex min-h-[var(--input-height)] w-full items-center justify-between gap-2 rounded-sm border bg-surface px-3 py-1.5 text-left text-sm text-ink transition-colors cursor-pointer',
                            'focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-border-focus',
                            'disabled:cursor-not-allowed disabled:opacity-50',
                            error
                                ? 'border-danger ring-3 ring-danger/15'
                                : 'border-border-strong hover:bg-subtle/40',
                        )}
                    >
                        {isMultiple ? (
                            selectedValues.length > 0 ? (
                                <span className="flex flex-wrap items-center gap-1.5">
                                    {selectedValues.map((val) => (
                                        <span
                                            key={val}
                                            className="inline-flex items-center gap-1 rounded-sm border border-border bg-subtle px-1.5 py-0.5 text-xs font-medium text-ink"
                                        >
                                            <span>{labelFor(val)}</span>
                                            {!disabled && (
                                                <span
                                                    role="button"
                                                    tabIndex={0}
                                                    aria-label={`Remove ${labelFor(val)}`}
                                                    onClick={(e) => {
                                                        e.stopPropagation();
                                                        removeMultiValue(val);
                                                    }}
                                                    onKeyDown={(e) => {
                                                        if (e.key === 'Enter' || e.key === ' ') {
                                                            e.preventDefault();
                                                            e.stopPropagation();
                                                            removeMultiValue(val);
                                                        }
                                                    }}
                                                    className="inline-flex h-3.5 w-3.5 items-center justify-center rounded-sm text-ink-muted hover:text-ink"
                                                >
                                                    <X className="h-3 w-3" aria-hidden="true" />
                                                </span>
                                            )}
                                        </span>
                                    ))}
                                </span>
                            ) : (
                                <span className="text-ink-muted">{placeholder}</span>
                            )
                        ) : selectedValues[0] ? (
                            <span className="truncate">{labelFor(selectedValues[0])}</span>
                        ) : (
                            <span className="text-ink-muted">{placeholder}</span>
                        )}
                        <ChevronsUpDown
                            className="h-3.5 w-3.5 shrink-0 text-ink-muted"
                            aria-hidden="true"
                        />
                    </button>
                </PopoverTrigger>
                <PopoverContent align="start" className="w-[var(--radix-popover-trigger-width)] min-w-[220px] p-0">
                    <Command>
                        <div className="border-b border-border px-2.5">
                            <CommandInput
                                placeholder={`Filter ${field.display.toLowerCase()}…`}
                                className="h-9 text-[13px]"
                            />
                        </div>
                        <CommandList className="max-h-56 p-1">
                            <CommandEmpty className="py-5 text-xs">No matching options.</CommandEmpty>
                            <CommandGroup>
                                {options.map((opt) => {
                                    const selected = selectedValues.includes(opt.value);
                                    return (
                                        <CommandItem
                                            key={opt.value}
                                            value={`${opt.label} ${opt.value}`}
                                            onSelect={() => handleSelect(opt.value)}
                                            className="h-8 text-[13px]"
                                        >
                                            <Check
                                                className={cn(
                                                    'h-3.5 w-3.5 shrink-0 text-signal-strong',
                                                    selected ? 'opacity-100' : 'opacity-0',
                                                )}
                                                strokeWidth={2}
                                                aria-hidden="true"
                                            />
                                            <span className="truncate">{opt.label}</span>
                                        </CommandItem>
                                    );
                                })}
                            </CommandGroup>
                        </CommandList>
                    </Command>
                </PopoverContent>
            </Popover>
        </FieldWrapper>
    );
}
