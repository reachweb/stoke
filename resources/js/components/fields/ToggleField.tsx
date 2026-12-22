import { AlertCircle } from 'lucide-react';
import { FieldLocalizationBadges } from '@/components/fields/FieldWrapper';
import { FieldTypeIcon } from '@/components/fields/FieldTypeIcon';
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
    context,
}: FieldComponentProps<boolean | null | undefined>) {
    const checked = Boolean(value);
    const localization = context?.localization;
    const isTopLevel = /^data\.[^.]+$/.test(name);
    const showLocalization = Boolean(isTopLevel && localization?.isLocalized);
    const isInherited = Boolean(
        showLocalization && localization?.nonLocalizableHandles.has(field.handle),
    );

    return (
        <div
            data-field-path={name}
            data-localization-state={
                isInherited ? 'inherited' : showLocalization ? 'localizable' : undefined
            }
            className="space-y-1.5"
        >
            <div
                className={cn(
                    'flex items-center justify-between gap-4 rounded-md border px-3.5 py-3 transition-colors',
                    isInherited ? 'bg-subtle/60' : 'bg-surface',
                    error ? 'border-danger ring-3 ring-danger/15' : 'border-border',
                )}
            >
                <div className="min-w-0 flex-1 space-y-0.5">
                    <div className="flex flex-wrap items-center gap-2">
                        <FieldTypeIcon type={field.type} />
                        <Label htmlFor={id} className="cursor-pointer font-medium text-ink">
                            {field.display}
                            {field.required && (
                                <span className="ml-0.5 text-ink" aria-hidden="true">
                                    *
                                </span>
                            )}
                        </Label>
                        {showLocalization && localization && (
                            <FieldLocalizationBadges
                                handle={field.handle}
                                localization={localization}
                            />
                        )}
                    </div>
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
