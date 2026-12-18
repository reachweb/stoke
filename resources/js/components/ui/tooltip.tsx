import * as React from 'react';
import * as TooltipPrimitive from '@radix-ui/react-tooltip';
import {
    useStudioFloatingZIndex,
    useStudioPortalContainer,
} from '@/components/studio/StudioPortalContext';
import { cn } from '@/lib/utils';

export const TooltipProvider = TooltipPrimitive.Provider;
export const Tooltip = TooltipPrimitive.Root;
export const TooltipTrigger = TooltipPrimitive.Trigger;

export interface TooltipContentProps
    extends React.ComponentPropsWithoutRef<typeof TooltipPrimitive.Content> {
    container?: HTMLElement | null;
}

export const TooltipContent = React.forwardRef<
    React.ComponentRef<typeof TooltipPrimitive.Content>,
    TooltipContentProps
>(({ className, sideOffset = 6, container, style, ...props }, ref) => {
    const studioContainer = useStudioPortalContainer();
    const floatingZIndex = useStudioFloatingZIndex();

    return (
        <TooltipPrimitive.Portal container={container ?? studioContainer}>
            <TooltipPrimitive.Content
                ref={ref}
                sideOffset={sideOffset}
                data-stoke-floating-overlay=""
                style={{ zIndex: floatingZIndex, ...style }}
                className={cn(
                    'overflow-hidden rounded-sm border border-border bg-elevated px-2.5 py-1 text-xs font-medium text-ink shadow-md',
                    className,
                )}
                {...props}
            />
        </TooltipPrimitive.Portal>
    );
});
TooltipContent.displayName = TooltipPrimitive.Content.displayName;
