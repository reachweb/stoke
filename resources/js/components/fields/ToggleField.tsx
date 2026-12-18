import { AlertCircle } from 'lucide-react';
import type { FieldComponentProps } from '@/components/fields/types';
import { Label } from '@/components/ui/label';
import { Switch } from '@/components/ui/switch';
import { cn } from '@/lib/utils';

/**
 * `toggle` fieldtype component (`T4.7`): Radix Switch inside a clean bordered row
 * with inline label + secondary description (matching `Hide from search engines` in `frame:f5i469orqq`).
 */
export function ToggleField({
    field,
    name,
    id,
    value,
    onChange,
    onBlur,
    error,
    disabled,
}: FieldComponentProps<boolean | null | undefined>) {
    const checked = Boolean(value);

    return (
        <div data-field-path={name} className="space-y-1.5">
            <div
                className={cn(
                    'flex items-center justify-between gap-4 rounded-md border bg-surface px-3.5 py-3 transition-colors',
                    error ? 'border-danger ring-3 ring-danger/15' : 'border-border',
                )}
            >
                <div className="min-w-0 flex-1 space-y-0.5">
                    <Label htmlFor={id} className="cursor-pointer font-medium text-ink">
                        {field.display}
                        {field.required && (
                            <span className="ml-0.5 text-accent" aria-hidden="true">
                                *
                            </span>
                        )}
                    </Label>
                    {field.instructions && (
                        <p className="text-xs leading-relaxed text-ink-muted">
                            {field.instructions}
                        </p>
                    )}
                </div>
                <Switch
                    id={id}
                    name={name}
                    checked={checked}
                    onCheckedChange={(next) => {
                        onChange(Boolean(next));
                        onBlur?.();
                    }}
                    disabled={disabled}
                    aria-invalid={Boolean(error)}
                />
            </div>

            {error && (
                <p
                    id={`${id}-error`}
                    role="alert"
                    className="flex items-start gap-1.5 text-xs font-medium text-danger"
                >
                    <AlertCircle className="mt-0.5 h-3.5 w-3.5 shrink-0" aria-hidden="true" />
                    <span>{error}</span>
                </p>
            )}
        </div>
    );
}
