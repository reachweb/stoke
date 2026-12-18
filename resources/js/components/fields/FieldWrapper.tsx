import * as React from 'react';
import { AlertCircle } from 'lucide-react';
import { Label } from '@/components/ui/label';
import { cn } from '@/lib/utils';

export interface FieldWrapperProps {
    id: string;
    name: string;
    label: string;
    handle?: string;
    required?: boolean;
    instructions?: string | null;
    error?: string;
    /** Optional right-aligned header hint (e.g. character counter `58 / 60` or `Optional`, per `frame:f5i469orqq`). */
    headerMeta?: React.ReactNode;
    /** Optional footer meta rendered below the input (e.g. route preview). */
    footerMeta?: React.ReactNode;
    hideLabel?: boolean;
    className?: string;
    children: React.ReactNode;
}

/**
 * Canonical Stoke field chrome shared across all 18 fieldtypes (`T4.6`, `T4.7`):
 * - 13px medium label + subtle Accent required marker + right-aligned counter/hint
 * - Inline danger error with `AlertCircle` icon (never color alone, Paraframe `frame:dgj56fw6qs`)
 * - `data-field-path` anchor for smooth "Jump to first error" scrolling
 */
export function FieldWrapper({
    id,
    name,
    label,
    handle,
    required = false,
    instructions,
    error,
    headerMeta,
    footerMeta,
    hideLabel = false,
    className,
    children,
}: FieldWrapperProps) {
    const errorId = `${id}-error`;
    const helpId = `${id}-help`;

    return (
        <div
            data-field-path={name}
            className={cn('group/field space-y-1.5', className)}
        >
            {!hideLabel && (
                <div className="flex items-baseline justify-between gap-2">
                    <div className="flex min-w-0 items-center gap-1.5">
                        <Label htmlFor={id} className="truncate">
                            {label}
                            {required && (
                                <span className="ml-0.5 text-accent" aria-hidden="true">
                                    *
                                </span>
                            )}
                        </Label>
                        {handle && (
                            <span className="hidden rounded-sm bg-subtle px-1 font-mono text-[10px] text-ink-muted opacity-0 transition-opacity group-hover/field:opacity-100 sm:inline">
                                {handle}
                            </span>
                        )}
                    </div>
                    {headerMeta && (
                        <div className="shrink-0 font-mono text-[11px] text-ink-muted tabular-nums">
                            {headerMeta}
                        </div>
                    )}
                </div>
            )}

            {children}

            {footerMeta}

            {error ? (
                <p
                    id={errorId}
                    role="alert"
                    className="flex items-start gap-1.5 text-xs font-medium leading-snug text-danger"
                >
                    <AlertCircle
                        className="mt-0.5 h-3.5 w-3.5 shrink-0"
                        strokeWidth={1.75}
                        aria-hidden="true"
                    />
                    <span>{error}</span>
                </p>
            ) : instructions ? (
                <p id={helpId} className="text-xs leading-relaxed text-ink-muted">
                    {instructions}
                </p>
            ) : null}
        </div>
    );
}
