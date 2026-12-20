import * as React from 'react';
import { toast } from 'sonner';
import type { SharedFlash } from '@/types/inertia';

/**
 * Bridges both Inertia v3 top-level `page.flash` (`inertia.flash(...)`) and session-shared
 * `page.props.flash` into Sonner toasts once per unique payload.
 *
 * Used by both `StudioLayout` and `AuthLayout` so flashed messages (such as session-expired
 * CSRF redirects landing on `/cp/login`) display consistently across every Control Panel view.
 */
export function useFlashToasts(nativeFlash?: SharedFlash, propFlash?: SharedFlash): void {
    const lastFlashRef = React.useRef<string>('');

    React.useEffect(() => {
        const merged = {
            success: nativeFlash?.success ?? propFlash?.success ?? null,
            error: nativeFlash?.error ?? propFlash?.error ?? null,
            warning: nativeFlash?.warning ?? propFlash?.warning ?? null,
            info: nativeFlash?.info ?? propFlash?.info ?? null,
            toast: nativeFlash?.toast ?? propFlash?.toast ?? null,
        };
        if (
            !merged.success &&
            !merged.error &&
            !merged.warning &&
            !merged.info &&
            !merged.toast
        ) {
            return;
        }
        const signature = JSON.stringify(merged);
        if (signature === lastFlashRef.current) return;
        lastFlashRef.current = signature;

        if (merged.toast?.title) {
            const opts = merged.toast.description
                ? { description: merged.toast.description }
                : undefined;
            if (merged.toast.variant === 'error') {
                toast.error(merged.toast.title, opts);
            } else if (merged.toast.variant === 'warning') {
                toast.warning(merged.toast.title, opts);
            } else if (merged.toast.variant === 'success') {
                toast.success(merged.toast.title, opts);
            } else {
                toast(merged.toast.title, opts);
            }
            return;
        }
        if (merged.success) toast.success(merged.success);
        if (merged.error) toast.error(merged.error);
        if (merged.warning) toast.warning(merged.warning);
        if (merged.info) toast(merged.info);
    }, [nativeFlash, propFlash]);
}
