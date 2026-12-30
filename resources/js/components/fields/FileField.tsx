import * as React from 'react';
import { Paperclip, X } from 'lucide-react';
import { FieldWrapper } from '@/components/fields/FieldWrapper';
import type { FieldComponentProps } from '@/components/fields/types';
import { cn } from '@/lib/utils';

/**
 * `file` fieldtype component (`T11.1`): represents visitor-uploaded private/ephemeral file
 * references isolated from the CMS media asset library.
 */
export function FileField({
    field,
    name,
    id,
    value,
    onChange,
    onBlur,
    error,
    disabled,
}: FieldComponentProps<string | string[] | null | undefined>) {
    const isMultiple = Boolean(
        field.isMultiple ??
            (field.config?.multiple === true ||
                (typeof field.config?.max_files === 'number' && field.config.max_files > 1)),
    );
    const allowedExtensions = Array.isArray(field.config?.allowed_extensions)
        ? (field.config.allowed_extensions as string[])
        : [];
    const maxSizeMb =
        typeof field.config?.max_size_mb === 'number' ? field.config.max_size_mb : 10;
    const storageMode =
        field.config?.storage_mode === 'ephemeral_email_only'
            ? 'Ephemeral email-only'
            : 'Private storage';

    const items = React.useMemo(() => {
        if (Array.isArray(value)) return value.filter((v): v is string => typeof v === 'string' && v.length > 0);
        if (typeof value === 'string' && value.length > 0) return [value];
        return [];
    }, [value]);

    const removeAt = (idx: number) => {
        const next = items.filter((_, i) => i !== idx);
        onChange(isMultiple ? next : (next[0] ?? null));
    };

    const hintParts = [
        allowedExtensions.length > 0 ? allowedExtensions.map((e) => e.toUpperCase()).join(', ') : null,
        `up to ${maxSizeMb} MB`,
        storageMode,
    ].filter(Boolean);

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
                onBlur={onBlur}
                className={cn(
                    'rounded-sm border border-dashed bg-subtle/40 px-3.5 py-3 text-sm transition-colors',
                    error ? 'border-danger ring-3 ring-danger/15' : 'border-border-strong',
                    disabled && 'opacity-60',
                )}
            >
                <div className="flex items-center gap-2.5 text-ink-secondary">
                    <Paperclip className="h-4 w-4 shrink-0 text-ink-muted" strokeWidth={1.75} aria-hidden="true" />
                    <div className="min-w-0 flex-1">
                        <div className="text-[13px] font-medium text-ink">
                            {isMultiple ? 'Drop files here or choose files' : 'Drop a file here or choose a file'}
                        </div>
                        <div className="text-xs text-ink-muted">{hintParts.join(' · ')}</div>
                    </div>
                </div>

                {items.length > 0 && (
                    <ul className="mt-2.5 space-y-1.5">
                        {items.map((item, idx) => (
                            <li
                                key={`${item}-${idx}`}
                                className="flex items-center justify-between gap-2 rounded-sm border border-border bg-surface px-2.5 py-1.5 text-xs"
                            >
                                <span className="truncate font-mono text-ink">{item}</span>
                                {!disabled && (
                                    <button
                                        type="button"
                                        onClick={() => removeAt(idx)}
                                        aria-label={`Remove ${item}`}
                                        className="text-ink-muted hover:text-ink cursor-pointer"
                                    >
                                        <X className="h-3.5 w-3.5" aria-hidden="true" />
                                    </button>
                                )}
                            </li>
                        ))}
                    </ul>
                )}
            </div>
        </FieldWrapper>
    );
}
