import * as React from 'react';
import {
    Sheet,
    SheetContent,
    SheetDescription,
    SheetTitle,
} from '@/components/ui/sheet';
import { cn } from '@/lib/utils';

export interface FormSlideoutProps {
    open: boolean;
    onClose: () => void;
    /** Accessible title announced by screen readers (`SheetTitle`). */
    title: string;
    /** Optional screen-reader description (`SheetDescription`). */
    description?: string;
    /** Set `false` when children render their own visible `<SheetTitle>` so no duplicate heading is emitted. */
    renderSrTitle?: boolean;
    /** Prevents closing on Escape or scrim click (e.g. while a delete confirmation or save is active). */
    preventClose?: boolean;
    className?: string;
    children: React.ReactNode;
}

/**
 * Shared 560px right-hand Form slideout backed by Radix Dialog (`Sheet`), providing proper
 * focus trapping, `aria-modal`, Escape dismissal, scrim click handling, and portal-safe stacking
 * across all Forms slideouts (`F7`, `F11`, Slack, Webhook).
 */
export function FormSlideout({
    open,
    onClose,
    title,
    description = 'Slideout panel',
    renderSrTitle = true,
    preventClose = false,
    className,
    children,
}: FormSlideoutProps) {
    return (
        <Sheet
            open={open}
            onOpenChange={(next) => {
                if (!next && !preventClose) {
                    onClose();
                }
            }}
        >
            <SheetContent
                side="right"
                hideCloseButton
                aria-label={title}
                onEscapeKeyDown={(e) => {
                    if (preventClose) e.preventDefault();
                }}
                onPointerDownOutside={(e) => {
                    if (preventClose) e.preventDefault();
                }}
                onInteractOutside={(e) => {
                    if (preventClose) e.preventDefault();
                }}
                className={cn(
                    'w-full max-w-[560px] rounded-l-xl border-l border-border bg-surface p-0 shadow-2xl',
                    className,
                )}
            >
                {renderSrTitle && <SheetTitle className="sr-only">{title}</SheetTitle>}
                <SheetDescription className="sr-only">{description}</SheetDescription>
                {children}
            </SheetContent>
        </Sheet>
    );
}
