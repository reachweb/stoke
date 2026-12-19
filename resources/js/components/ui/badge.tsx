import * as React from 'react';
import { cva, type VariantProps } from 'class-variance-authority';
import { cn } from '@/lib/utils';

export const badgeVariants = cva(
    'inline-flex items-center gap-1 rounded-sm border px-1.5 py-0.5 text-xs font-medium leading-4 whitespace-nowrap transition-colors',
    {
        variants: {
            variant: {
                default: 'border-border bg-surface text-ink',
                subtle: 'border-border bg-subtle text-ink-secondary',
                mono: 'border-border bg-subtle font-mono text-[11px] text-ink-secondary tabular-nums',
                accent: 'border-border-accent-soft bg-accent-soft text-ink font-medium',
                published: 'border-border bg-published-soft text-published',
                draft: 'border-warning-border bg-warning-soft text-draft',
                review: 'border-warning-border bg-warning-soft text-review',
                scheduled: 'border-border bg-scheduled-soft text-scheduled',
                danger: 'border-danger-border bg-danger-soft text-danger',
                ai: 'border-ai-border bg-ai-soft text-ai',
                'ai-solid': 'border-ai bg-ai text-on-ai rounded-full px-1.5 font-semibold text-[11px]',
            },
        },
        defaultVariants: {
            variant: 'default',
        },
    },
);

export interface BadgeProps
    extends React.HTMLAttributes<HTMLSpanElement>,
        VariantProps<typeof badgeVariants> {}

export function Badge({ className, variant, ...props }: BadgeProps) {
    return <span className={cn(badgeVariants({ variant }), className)} {...props} />;
}
