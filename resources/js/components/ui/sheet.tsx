import * as React from 'react';
import * as DialogPrimitive from '@radix-ui/react-dialog';
import { cva, type VariantProps } from 'class-variance-authority';
import { X } from 'lucide-react';
import {
    isFloatingOverlayTarget,
    StudioPortalProvider,
} from '@/components/studio/StudioPortalContext';
import { cn } from '@/lib/utils';

export const Sheet = DialogPrimitive.Root;
export const SheetTrigger = DialogPrimitive.Trigger;
export const SheetClose = DialogPrimitive.Close;
export const SheetPortal = DialogPrimitive.Portal;

export const SheetOverlay = React.forwardRef<
    React.ComponentRef<typeof DialogPrimitive.Overlay>,
    React.ComponentPropsWithoutRef<typeof DialogPrimitive.Overlay>
>(({ className, ...props }, ref) => (
    <DialogPrimitive.Overlay
        ref={ref}
        className={cn('fixed inset-0 z-50 bg-scrim transition-opacity', className)}
        {...props}
    />
));
SheetOverlay.displayName = DialogPrimitive.Overlay.displayName;

const sheetVariants = cva(
    'fixed z-[51] flex flex-col bg-surface text-ink shadow-slideout focus-visible:outline-none',
    {
        variants: {
            side: {
                left: 'inset-y-0 left-0 h-full w-[316px] max-w-[85vw] rounded-r-lg border-r border-border',
                right: 'inset-y-0 right-0 h-full w-full max-w-2xl rounded-l-lg border-l border-border',
                bottom: 'inset-x-0 bottom-0 max-h-[85vh] w-full rounded-t-lg border-t border-border',
                top: 'inset-x-0 top-0 max-h-[85vh] w-full rounded-b-lg border-b border-border',
            },
        },
        defaultVariants: {
            side: 'right',
        },
    },
);

export interface SheetContentProps
    extends React.ComponentPropsWithoutRef<typeof DialogPrimitive.Content>,
        VariantProps<typeof sheetVariants> {
    hideCloseButton?: boolean;
    floatingZIndex?: number;
}

export const SheetContent = React.forwardRef<
    React.ComponentRef<typeof DialogPrimitive.Content>,
    SheetContentProps
>(
    (
        {
            side = 'right',
            className,
            children,
            hideCloseButton = false,
            floatingZIndex = 55,
            onPointerDownOutside,
            onInteractOutside,
            onFocusOutside,
            ...props
        },
        ref,
    ) => {
        const [portalContainer, setPortalContainer] = React.useState<HTMLDivElement | null>(null);

        return (
            <SheetPortal>
                <SheetOverlay />
                <DialogPrimitive.Content
                    ref={ref}
                    onPointerDownOutside={(event) => {
                        if (isFloatingOverlayTarget(event)) {
                            event.preventDefault();
                            return;
                        }
                        onPointerDownOutside?.(event);
                    }}
                    onInteractOutside={(event) => {
                        if (isFloatingOverlayTarget(event)) {
                            event.preventDefault();
                            return;
                        }
                        onInteractOutside?.(event);
                    }}
                    onFocusOutside={(event) => {
                        if (isFloatingOverlayTarget(event)) {
                            event.preventDefault();
                            return;
                        }
                        onFocusOutside?.(event);
                    }}
                    className={cn(sheetVariants({ side }), className)}
                    {...props}
                >
                    <StudioPortalProvider
                        container={portalContainer}
                        floatingZIndex={floatingZIndex}
                    >
                        {children}
                    </StudioPortalProvider>
                    <div ref={setPortalContainer} data-stoke-portal-root="" />
                    {!hideCloseButton && (
                        <DialogPrimitive.Close
                            className="absolute right-3 top-3 inline-flex h-9 w-9 items-center justify-center rounded-md text-ink-secondary transition-colors hover:bg-subtle hover:text-ink focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-border-focus cursor-pointer"
                            aria-label="Close navigation"
                        >
                            <X className="h-[18px] w-[18px]" strokeWidth={1.75} aria-hidden="true" />
                        </DialogPrimitive.Close>
                    )}
                </DialogPrimitive.Content>
            </SheetPortal>
        );
    },
);
SheetContent.displayName = DialogPrimitive.Content.displayName;

export const SheetTitle = React.forwardRef<
    React.ComponentRef<typeof DialogPrimitive.Title>,
    React.ComponentPropsWithoutRef<typeof DialogPrimitive.Title>
>(({ className, ...props }, ref) => (
    <DialogPrimitive.Title
        ref={ref}
        className={cn('text-base font-semibold text-ink', className)}
        {...props}
    />
));
SheetTitle.displayName = DialogPrimitive.Title.displayName;

export const SheetDescription = React.forwardRef<
    React.ComponentRef<typeof DialogPrimitive.Description>,
    React.ComponentPropsWithoutRef<typeof DialogPrimitive.Description>
>(({ className, ...props }, ref) => (
    <DialogPrimitive.Description
        ref={ref}
        className={cn('text-sm text-ink-secondary', className)}
        {...props}
    />
));
SheetDescription.displayName = DialogPrimitive.Description.displayName;
