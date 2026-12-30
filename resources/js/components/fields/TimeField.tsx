import { Clock, X } from 'lucide-react';
import { FieldWrapper } from '@/components/fields/FieldWrapper';
import type { FieldComponentProps } from '@/components/fields/types';
import { cn } from '@/lib/utils';

/**
 * `time` fieldtype component (`T11.1`): standalone 24-hour wall-clock time input (`HH:MM` / `HH:MM:SS`)
 * supporting `min_time`, `max_time`, and `step_minutes` config keys.
 */
export function TimeField({
    field,
    name,
    id,
    value,
    onChange,
    onBlur,
    error,
    disabled,
}: FieldComponentProps<string | null | undefined>) {
    const strValue = typeof value === 'string' ? value : '';
    const minTime = typeof field.config?.min_time === 'string' ? field.config.min_time : undefined;
    const maxTime = typeof field.config?.max_time === 'string' ? field.config.max_time : undefined;
    const stepMinutes =
        typeof field.config?.step_minutes === 'number' && field.config.step_minutes >= 1
            ? field.config.step_minutes * 60
            : undefined;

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
            <div className="relative flex items-center gap-1.5">
                <div className="relative flex-1">
                    <Clock
                        className="pointer-events-none absolute left-3 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-ink-muted"
                        strokeWidth={1.75}
                        aria-hidden="true"
                    />
                    <input
                        id={id}
                        name={name}
                        type="time"
                        value={strValue}
                        min={minTime}
                        max={maxTime}
                        step={stepMinutes}
                        disabled={disabled}
                        aria-invalid={Boolean(error)}
                        onChange={(e) => onChange(e.target.value || null)}
                        onBlur={onBlur}
                        className={cn(
                            'flex h-[var(--input-height)] w-full rounded-sm border bg-surface pl-9 pr-3 font-mono text-sm tabular-nums text-ink transition-colors',
                            'focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-border-focus',
                            'disabled:cursor-not-allowed disabled:opacity-50',
                            error ? 'border-danger ring-3 ring-danger/15' : 'border-border-strong',
                        )}
                    />
                </div>
                {!field.required && strValue && !disabled && (
                    <button
                        type="button"
                        onClick={() => onChange(null)}
                        aria-label={`Clear ${field.display}`}
                        className="inline-flex h-[var(--input-height)] w-8 shrink-0 items-center justify-center rounded-sm border border-border text-ink-muted transition-colors hover:bg-subtle hover:text-ink cursor-pointer"
                    >
                        <X className="h-3.5 w-3.5" aria-hidden="true" />
                    </button>
                )}
            </div>
        </FieldWrapper>
    );
}
