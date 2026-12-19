import * as React from 'react';
import { Slot } from '@radix-ui/react-slot';
import { cva, type VariantProps } from 'class-variance-authority';
import { cn } from '@/lib/utils';

export const buttonVariants = cva(
    'inline-flex items-center justify-center gap-1.5 whitespace-nowrap rounded-md text-sm font-medium transition-colors disabled:pointer-events-none disabled:opacity-50 [&_svg]:pointer-events-none [&_svg]:shrink-0 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-border-focus cursor-pointer select-none',
    {
        variants: {
            variant: {
                default:
                    'bg-accent text-on-accent border border-accent shadow-sm hover:bg-accent-hover hover:border-accent-hover',
                secondary:
                    'bg-surface text-ink border border-border-strong shadow-sm hover:bg-subtle',
                outline:
                    'bg-surface text-ink border border-border shadow-sm hover:bg-subtle',
                ghost: 'bg-transparent text-ink-secondary border border-transparent hover:bg-subtle hover:text-ink',
                destructive:
                    'bg-danger-fill text-on-danger border border-danger-fill shadow-sm hover:bg-danger-fill/90 hover:border-danger-fill/90',
                'destructive-ghost':
                    'bg-transparent text-danger border border-transparent hover:bg-danger-soft',
                link: 'bg-transparent text-ink underline underline-offset-4 decoration-border-strong hover:decoration-signal-strong p-0 h-auto',
            },
            size: {
                default: 'h-[var(--input-height)] px-4',
                sm: 'h-8 px-3 text-[13px]',
                lg: 'h-10 px-4 text-sm',
                icon: 'h-[var(--input-height)] w-[var(--input-height)] p-0',
                'icon-sm': 'h-8 w-8 p-0',
            },
        },
        defaultVariants: {
            variant: 'default',
            size: 'default',
        },
    },
);

export interface ButtonProps
    extends React.ButtonHTMLAttributes<HTMLButtonElement>,
        VariantProps<typeof buttonVariants> {
    asChild?: boolean;
}

export const Button = React.forwardRef<HTMLButtonElement, ButtonProps>(
    ({ className, variant, size, asChild = false, ...props }, ref) => {
        const Comp = asChild ? Slot : 'button';
        return (
            <Comp
                className={cn(buttonVariants({ variant, size, className }))}
                ref={ref}
                {...props}
            />
        );
    },
);
Button.displayName = 'Button';
