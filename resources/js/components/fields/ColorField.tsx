import * as React from 'react';
import { Palette, X } from 'lucide-react';
import { FieldWrapper } from '@/components/fields/FieldWrapper';
import type { FieldComponentProps } from '@/components/fields/types';
import { Input } from '@/components/ui/input';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import { isValidHexColor, parseHexRgb, relativeLuminance } from '@/hooks/useTheme';
import { cn } from '@/lib/utils';

const COLOR_HEX_PATTERN = /^#([0-9a-fA-F]{3}|[0-9a-fA-F]{6}|[0-9a-fA-F]{8})$/;

function computeContrastBadge(hex: string): { ratio: string; grade: 'AAA' | 'AA' | 'Low' } | null {
    const normalized = hex.trim();
    const sixOrThree =
        normalized.length === 9 ? normalized.slice(0, 7) : normalized;
    if (!isValidHexColor(sixOrThree)) return null;
    const [r, g, b] = parseHexRgb(sixOrThree);
    const lum = relativeLuminance(r, g, b);
    // Evaluate best contrast against standard white (luminance 1.0) vs obsidian-950 (luminance 0.0041).
    const onWhite = (1.0 + 0.05) / (lum + 0.05);
    const onDark = (lum + 0.05) / (0.0041 + 0.05);
    const best = Math.max(onWhite, onDark);
    const grade = best >= 7 ? 'AAA' : best >= 4.5 ? 'AA' : 'Low';
    return { ratio: `${best.toFixed(1)}:1`, grade };
}

/**
 * `color` fieldtype component (`T4.7`): swatch popover sourced from Blueprint/config presets,
 * validated hex input, and live WCAG contrast ratio badge. Contains zero hardcoded hex literals.
 */
export function ColorField({
    field,
    name,
    id,
    value,
    onChange,
    onBlur,
    error,
    disabled,
    context,
}: FieldComponentProps<string | null | undefined>) {
    const strVal = typeof value === 'string' ? value : '';
    const isValid = strVal.length > 0 && COLOR_HEX_PATTERN.test(strVal.trim());
    const [open, setOpen] = React.useState(false);

    const presets = React.useMemo(() => {
        const cfgPresets = Array.isArray(field.config?.presets)
            ? field.config.presets.filter(
                  (c): c is string => typeof c === 'string' && COLOR_HEX_PATTERN.test(c.trim()),
              )
            : [];
        if (cfgPresets.length > 0) return cfgPresets;
        return (context?.colorPresets ?? []).filter((c) => COLOR_HEX_PATTERN.test(c.trim()));
    }, [context?.colorPresets, field.config?.presets]);

    const contrast = React.useMemo(
        () => (isValid ? computeContrastBadge(strVal) : null),
        [isValid, strVal],
    );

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
            headerMeta={
                contrast ? (
                    <span
                        className={cn(
                            'rounded-[4px] border px-1.5 py-0.5 text-[10px] font-medium',
                            contrast.grade === 'Low'
                                ? 'border-warning-border bg-warning-soft text-draft'
                                : 'border-border bg-subtle text-ink-secondary',
                        )}
                    >
                        {contrast.grade} · {contrast.ratio}
                    </span>
                ) : undefined
            }
        >
            <div className="flex items-center gap-2">
                <Popover open={open} onOpenChange={setOpen}>
                    <PopoverTrigger asChild>
                        <button
                            type="button"
                            disabled={disabled}
                            aria-label={`Choose ${field.display} swatch`}
                            className="inline-flex h-[var(--input-height)] w-[var(--input-height)] shrink-0 items-center justify-center rounded-sm border border-border-strong bg-surface p-1 transition-colors hover:bg-subtle disabled:opacity-50 cursor-pointer"
                        >
                            {isValid ? (
                                <span
                                    className="h-full w-full rounded-[3px] border border-border"
                                    style={{ backgroundColor: strVal.trim() }}
                                />
                            ) : (
                                <Palette className="h-4 w-4 text-ink-muted" aria-hidden="true" />
                            )}
                        </button>
                    </PopoverTrigger>
                    <PopoverContent align="start" className="w-60 space-y-2.5 p-3">
                        <div className="text-[11px] font-medium uppercase tracking-[0.6px] text-ink-muted">
                            Palette swatches
                        </div>
                        {presets.length > 0 ? (
                            <div className="grid grid-cols-5 gap-2">
                                {presets.map((swatch) => {
                                    const active =
                                        strVal.trim().toLowerCase() === swatch.trim().toLowerCase();
                                    return (
                                        <button
                                            key={swatch}
                                            type="button"
                                            title={swatch}
                                            aria-label={`Select color ${swatch}`}
                                            onClick={() => {
                                                onChange(swatch);
                                                setOpen(false);
                                                onBlur?.();
                                            }}
                                            className={cn(
                                                'h-8 w-full rounded-sm border transition-transform hover:scale-105 cursor-pointer',
                                                active
                                                    ? 'border-signal-strong ring-2 ring-signal-strong ring-offset-1'
                                                    : 'border-border-strong',
                                            )}
                                            style={{ backgroundColor: swatch }}
                                        />
                                    );
                                })}
                            </div>
                        ) : (
                            <p className="text-xs text-ink-muted">
                                Enter a hex color value directly.
                            </p>
                        )}
                    </PopoverContent>
                </Popover>

                <Input
                    id={id}
                    name={name}
                    type="text"
                    value={strVal}
                    onChange={(e) => onChange(e.target.value)}
                    onBlur={onBlur}
                    placeholder="#RRGGBB"
                    disabled={disabled}
                    aria-invalid={Boolean(error)}
                    className="font-mono text-[13px] uppercase"
                />

                {!field.required && strVal && !disabled && (
                    <button
                        type="button"
                        onClick={() => onChange(null)}
                        aria-label={`Clear ${field.display}`}
                        className="inline-flex h-[var(--input-height)] w-8 shrink-0 items-center justify-center rounded-sm border border-border text-ink-muted hover:bg-subtle hover:text-ink cursor-pointer"
                    >
                        <X className="h-3.5 w-3.5" aria-hidden="true" />
                    </button>
                )}
            </div>
        </FieldWrapper>
    );
}
