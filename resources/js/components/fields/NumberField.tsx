import { FieldWrapper } from '@/components/fields/FieldWrapper';
import type { FieldComponentProps } from '@/components/fields/types';
import { Input } from '@/components/ui/input';
import { cn } from '@/lib/utils';

/**
 * `number` fieldtype component (`T4.7`): step/min/max bounds, optional prefix/suffix (`$`, `%`, `px`),
 * and `tabular-nums` alignment. Emits `number | null` cleanly.
 */
export function NumberField({
    field,
    name,
    id,
    value,
    onChange,
    onBlur,
    error,
    disabled,
}: FieldComponentProps<number | string | null | undefined>) {
    const isInteger = Boolean(field.config?.integer);
    const step =
        typeof field.config?.step === 'number'
            ? field.config.step
            : isInteger
              ? 1
              : 'any';
    const minRule = field.validate?.find(
        (r): r is { rule: 'min'; value: number } => r.rule === 'min',
    );
    const maxRule = field.validate?.find(
        (r): r is { rule: 'max'; value: number } => r.rule === 'max',
    );
    const min =
        minRule?.value ?? (typeof field.config?.min === 'number' ? field.config.min : undefined);
    const max =
        maxRule?.value ?? (typeof field.config?.max === 'number' ? field.config.max : undefined);
    const prefix = typeof field.config?.prefix === 'string' ? field.config.prefix : undefined;
    const suffix = typeof field.config?.suffix === 'string' ? field.config.suffix : undefined;
    const placeholder =
        typeof field.config?.placeholder === 'string' ? field.config.placeholder : undefined;

    const displayVal =
        typeof value === 'number' && Number.isFinite(value)
            ? String(value)
            : typeof value === 'string'
              ? value
              : '';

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
            <div className="flex items-stretch">
                {prefix && (
                    <span className="inline-flex items-center rounded-l-sm border border-r-0 border-border-strong bg-subtle px-2.5 font-mono text-xs text-ink-muted">
                        {prefix}
                    </span>
                )}
                <Input
                    id={id}
                    name={name}
                    type="number"
                    step={step}
                    min={min}
                    max={max}
                    value={displayVal}
                    onChange={(e) => {
                        const raw = e.target.value;
                        if (raw === '') {
                            onChange(null);
                            return;
                        }
                        const parsed = isInteger ? Number.parseInt(raw, 10) : Number(raw);
                        onChange(Number.isFinite(parsed) ? parsed : null);
                    }}
                    onBlur={onBlur}
                    placeholder={placeholder}
                    disabled={disabled}
                    aria-invalid={Boolean(error)}
                    className={cn(
                        'tabular-nums',
                        prefix && 'rounded-l-none',
                        suffix && 'rounded-r-none',
                    )}
                />
                {suffix && (
                    <span className="inline-flex items-center rounded-r-sm border border-l-0 border-border-strong bg-subtle px-2.5 font-mono text-xs text-ink-muted">
                        {suffix}
                    </span>
                )}
            </div>
        </FieldWrapper>
    );
}
