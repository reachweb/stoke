import * as React from 'react';
import { ChevronDown } from 'lucide-react';
import { cn } from '@/lib/utils';

export interface NativeSelectProps
    extends Omit<React.SelectHTMLAttributes<HTMLSelectElement>, 'size'> {
    wrapperClassName?: string;
    iconClassName?: string;
}

/**
 * Accessible native `<select>` styled with Stoke's 3-layer tokens, custom
 * `ChevronDown` indicator, and preserved `:focus-visible` keyboard focus ring.
 */
export const NativeSelect = React.forwardRef<HTMLSelectElement, NativeSelectProps>(
    function NativeSelect(
        { className, wrapperClassName, iconClassName, children, ...props },
        ref,
    ) {
        return (
            <div className={cn('relative', wrapperClassName)}>
                <select
                    ref={ref}
                    className={cn(
                        'h-9 w-full appearance-none rounded-md border border-border-input bg-surface pl-3 pr-9 text-[13px] font-medium text-ink shadow-xs transition-colors hover:border-border-strong focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-border-focus disabled:cursor-not-allowed disabled:opacity-60',
                        className,
                    )}
                    {...props}
                >
                    {children}
                </select>
                <ChevronDown
                    aria-hidden="true"
                    className={cn(
                        'pointer-events-none absolute right-2.5 top-1/2 h-4 w-4 -translate-y-1/2 text-ink-muted',
                        iconClassName,
                    )}
                    strokeWidth={1.75}
                />
            </div>
        );
    },
);
