import * as React from 'react';
import * as DialogPrimitive from '@radix-ui/react-dialog';
import { X } from 'lucide-react';
import {
    isFloatingOverlayTarget,
    StudioPortalProvider,
} from '@/components/studio/StudioPortalContext';
import { cn } from '@/lib/utils';

export const Dialog = DialogPrimitive.Root;
export const DialogTrigger = DialogPrimitive.Trigger;
export const DialogPortal = DialogPrimitive.Portal;
export const DialogClose = DialogPrimitive.Close;

export const DialogOverlay = React.forwardRef<
    React.ComponentRef<typeof DialogPrimitive.Overlay>,
    React.ComponentPropsWithoutRef<typeof DialogPrimitive.Overlay>
>(({ className, ...props }, ref) => (
    <DialogPrimitive.Overlay
        ref={ref}
        className={cn(
            'fixed inset-0 z-[110] bg-scrim transition-opacity',
            className,
        )}
        {...props}
    />
));
DialogOverlay.displayName = DialogPrimitive.Overlay.displayName;

export interface DialogContentProps
    extends React.ComponentPropsWithoutRef<typeof DialogPrimitive.Content> {
    hideCloseButton?: boolean;
    overlayClassName?: string;
    floatingZIndex?: number;
}

export const DialogContent = React.forwardRef<
    React.ComponentRef<typeof DialogPrimitive.Content>,
    DialogContentProps
>(
    (
        {
            className,
            children,
            hideCloseButton = false,
            overlayClassName,
            floatingZIndex = 115,
            onPointerDownOutside,
            onInteractOutside,
            onFocusOutside,
            ...props
        },
        ref,
    ) => {
        const [portalContainer, setPortalContainer] = React.useState<HTMLDivElement | null>(null);

        return (
            <DialogPortal>
                <DialogOverlay className={overlayClassName} />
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
                    className={cn(
                        'fixed left-1/2 top-1/2 z-[110] grid w-[calc(100%-2rem)] max-w-lg -translate-x-1/2 -translate-y-1/2 gap-4 rounded-lg border border-border-strong bg-elevated p-6 text-ink shadow-dialog',
                        'focus-visible:outline-none',
                        className,
                    )}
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
                            className="absolute right-4 top-4 inline-flex h-8 w-8 items-center justify-center rounded-md text-ink-muted transition-colors hover:bg-subtle hover:text-ink focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-border-focus cursor-pointer"
                            aria-label="Close"
                        >
                            <X className="h-4 w-4" strokeWidth={1.75} aria-hidden="true" />
                        </DialogPrimitive.Close>
                    )}
                </DialogPrimitive.Content>
            </DialogPortal>
        );
    },
);
DialogContent.displayName = DialogPrimitive.Content.displayName;

export function DialogHeader({ className, ...props }: React.HTMLAttributes<HTMLDivElement>) {
    return (
        <div
            className={cn('flex flex-col space-y-1.5 text-left', className)}
            {...props}
        />
    );
}

export function DialogFooter({ className, ...props }: React.HTMLAttributes<HTMLDivElement>) {
    return (
        <div
            className={cn('flex flex-col-reverse gap-2 sm:flex-row sm:justify-end', className)}
            {...props}
        />
    );
}

export const DialogTitle = React.forwardRef<
    React.ComponentRef<typeof DialogPrimitive.Title>,
    React.ComponentPropsWithoutRef<typeof DialogPrimitive.Title>
>(({ className, ...props }, ref) => (
    <DialogPrimitive.Title
        ref={ref}
        className={cn('text-lg font-semibold leading-snug tracking-tight text-ink', className)}
        {...props}
    />
));
DialogTitle.displayName = DialogPrimitive.Title.displayName;

export const DialogDescription = React.forwardRef<
    React.ComponentRef<typeof DialogPrimitive.Description>,
    React.ComponentPropsWithoutRef<typeof DialogPrimitive.Description>
>(({ className, ...props }, ref) => (
    <DialogPrimitive.Description
        ref={ref}
        className={cn('text-sm leading-relaxed text-ink-secondary', className)}
        {...props}
    />
));
DialogDescription.displayName = DialogPrimitive.Description.displayName;
