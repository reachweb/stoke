import * as React from 'react';
import * as PopoverPrimitive from '@radix-ui/react-popover';
import {
    useStudioFloatingZIndex,
    useStudioPortalContainer,
} from '@/components/studio/StudioPortalContext';
import { cn } from '@/lib/utils';

export const Popover = PopoverPrimitive.Root;
export const PopoverTrigger = PopoverPrimitive.Trigger;
export const PopoverAnchor = PopoverPrimitive.Anchor;

export interface PopoverContentProps
    extends React.ComponentPropsWithoutRef<typeof PopoverPrimitive.Content> {
    container?: HTMLElement | null;
}

export const PopoverContent = React.forwardRef<
    React.ComponentRef<typeof PopoverPrimitive.Content>,
    PopoverContentProps
>(({ className, align = 'center', sideOffset = 6, container, style, ...props }, ref) => {
    const studioContainer = useStudioPortalContainer();
    const floatingZIndex = useStudioFloatingZIndex();

    return (
        <PopoverPrimitive.Portal container={container ?? studioContainer}>
            <PopoverPrimitive.Content
                ref={ref}
                align={align}
                sideOffset={sideOffset}
                data-stoke-floating-overlay=""
                style={{ zIndex: floatingZIndex, ...style }}
                className={cn(
                    'w-72 rounded-md border border-border bg-elevated p-3 text-ink shadow-md outline-none',
                    className,
                )}
                {...props}
            />
        </PopoverPrimitive.Portal>
    );
});
PopoverContent.displayName = PopoverPrimitive.Content.displayName;
