import * as React from 'react';
import * as SelectPrimitive from '@radix-ui/react-select';
import { Check, ChevronDown, ChevronUp } from 'lucide-react';
import {
    useStudioFloatingZIndex,
    useStudioPortalContainer,
} from '@/components/studio/StudioPortalContext';
import { cn } from '@/lib/utils';

export const Select = SelectPrimitive.Root;
export const SelectGroup = SelectPrimitive.Group;
export const SelectValue = SelectPrimitive.Value;

export const SelectTrigger = React.forwardRef<
    React.ComponentRef<typeof SelectPrimitive.Trigger>,
    React.ComponentPropsWithoutRef<typeof SelectPrimitive.Trigger>
>(({ className, children, ...props }, ref) => (
    <SelectPrimitive.Trigger
        ref={ref}
        className={cn(
            'flex h-[var(--input-height)] w-full items-center justify-between gap-2 rounded-sm border border-border-strong bg-surface px-3 text-sm text-ink placeholder:text-ink-muted transition-colors cursor-pointer',
            'focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-border-focus',
            'disabled:cursor-not-allowed disabled:opacity-50 [&>span]:line-clamp-1',
            className,
        )}
        {...props}
    >
        {children}
        <SelectPrimitive.Icon asChild>
            <ChevronDown className="h-4 w-4 text-ink-muted shrink-0" aria-hidden="true" />
        </SelectPrimitive.Icon>
    </SelectPrimitive.Trigger>
));
SelectTrigger.displayName = SelectPrimitive.Trigger.displayName;

export interface SelectContentProps
    extends React.ComponentPropsWithoutRef<typeof SelectPrimitive.Content> {
    container?: HTMLElement | null;
}

export const SelectContent = React.forwardRef<
    React.ComponentRef<typeof SelectPrimitive.Content>,
    SelectContentProps
>(({ className, children, position = 'popper', container, style, ...props }, ref) => {
    const studioContainer = useStudioPortalContainer();
    const floatingZIndex = useStudioFloatingZIndex();

    return (
        <SelectPrimitive.Portal container={container ?? studioContainer}>
            <SelectPrimitive.Content
                ref={ref}
                position={position}
                data-stoke-floating-overlay=""
                style={{ zIndex: floatingZIndex, ...style }}
                className={cn(
                    'relative max-h-72 min-w-[8rem] overflow-hidden rounded-md border border-border bg-elevated text-ink shadow-md',
                    position === 'popper' && 'translate-y-1',
                    className,
                )}
                {...props}
            >
                <SelectPrimitive.ScrollUpButton className="flex items-center justify-center py-1 text-ink-muted">
                    <ChevronUp className="h-3.5 w-3.5" aria-hidden="true" />
                </SelectPrimitive.ScrollUpButton>
                <SelectPrimitive.Viewport
                    className={cn(
                        'p-1',
                        position === 'popper' &&
                            'h-[var(--radix-select-trigger-height)] w-full min-w-[var(--radix-select-trigger-width)]',
                    )}
                >
                    {children}
                </SelectPrimitive.Viewport>
                <SelectPrimitive.ScrollDownButton className="flex items-center justify-center py-1 text-ink-muted">
                    <ChevronDown className="h-3.5 w-3.5" aria-hidden="true" />
                </SelectPrimitive.ScrollDownButton>
            </SelectPrimitive.Content>
        </SelectPrimitive.Portal>
    );
});
SelectContent.displayName = SelectPrimitive.Content.displayName;

export const SelectItem = React.forwardRef<
    React.ComponentRef<typeof SelectPrimitive.Item>,
    React.ComponentPropsWithoutRef<typeof SelectPrimitive.Item>
>(({ className, children, ...props }, ref) => (
    <SelectPrimitive.Item
        ref={ref}
        className={cn(
            'relative flex w-full cursor-pointer select-none items-center rounded-sm py-1.5 pl-8 pr-2.5 text-[13px] text-ink outline-none focus:bg-subtle data-[disabled]:pointer-events-none data-[disabled]:opacity-50',
            className,
        )}
        {...props}
    >
        <span className="absolute left-2 flex h-3.5 w-3.5 items-center justify-center">
            <SelectPrimitive.ItemIndicator>
                <Check className="h-3.5 w-3.5 text-signal-strong" strokeWidth={2} aria-hidden="true" />
            </SelectPrimitive.ItemIndicator>
        </span>
        <SelectPrimitive.ItemText>{children}</SelectPrimitive.ItemText>
    </SelectPrimitive.Item>
));
SelectItem.displayName = SelectPrimitive.Item.displayName;
