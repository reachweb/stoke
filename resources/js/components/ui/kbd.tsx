import * as React from 'react';
import { cn } from '@/lib/utils';

export interface KbdProps extends React.HTMLAttributes<HTMLElement> {
    variant?: 'default' | 'on-accent';
}

export function Kbd({ className, variant = 'default', ...props }: KbdProps) {
    return (
        <kbd
            className={cn(
                'inline-flex items-center justify-center rounded-[4px] font-mono text-[11px] leading-[18px] px-[5px] font-normal select-none tabular-nums',
                variant === 'on-accent'
                    ? 'bg-on-accent/18 text-on-accent'
                    : 'border border-border bg-surface text-ink-secondary',
                className,
            )}
            {...props}
        />
    );
}
