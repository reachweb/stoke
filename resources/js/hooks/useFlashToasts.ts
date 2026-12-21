import * as React from 'react';
import { toast } from 'sonner';
import type { SharedFlash } from '@/types/inertia';

const consumedFlashObjects = new WeakSet<object>();
let historyRestoreActive = false;

if (typeof window !== 'undefined') {
    window.addEventListener('popstate', () => {
        historyRestoreActive = true;
    });
}

function hasFlashContent(flash: SharedFlash | null | undefined): flash is SharedFlash {
    if (!flash || typeof flash !== 'object') {
        return false;
    }
    return Boolean(
        flash.success || flash.error || flash.warning || flash.info || flash.toast?.title,
    );
}

function flashSignature(flash: SharedFlash): string {
    return JSON.stringify({
        success: flash.success ?? null,
        error: flash.error ?? null,
        warning: flash.warning ?? null,
        info: flash.info ?? null,
        toast: flash.toast ?? null,
    });
}

function emitFlashPayload(flash: SharedFlash): void {
    if (flash.toast?.title) {
        const opts = flash.toast.description
            ? { description: flash.toast.description }
            : undefined;
        if (flash.toast.variant === 'error') {
            toast.error(flash.toast.title, opts);
        } else if (flash.toast.variant === 'warning') {
            toast.warning(flash.toast.title, opts);
        } else if (flash.toast.variant === 'success') {
            toast.success(flash.toast.title, opts);
        } else {
            toast(flash.toast.title, opts);
        }
        return;
    }
    if (flash.success) toast.success(flash.success);
    if (flash.error) toast.error(flash.error);
    if (flash.warning) toast.warning(flash.warning);
    if (flash.info) toast(flash.info);
}

/**
 * Emits a Sonner toast for an Inertia v3 top-level `page.flash` object at most once per object
 * reference. Shared by `router.on('flash', ...)` in `app.tsx` and `useFlashToasts` so native
 * flashes never double-toast while consecutive identical visits with fresh payloads each toast.
 */
export function dispatchFlashToast(flash: SharedFlash | null | undefined): boolean {
    if (!hasFlashContent(flash)) {
        return false;
    }
    if (consumedFlashObjects.has(flash)) {
        return false;
    }
    consumedFlashObjects.add(flash);
    emitFlashPayload(flash);
    return true;
}

/**
 * Tracks whether the current navigation is a browser Back/Forward (`popstate`) history restore
 * so stale `page.props.flash` objects deserialized from `history.state` do not replay.
 */
export function setFlashHistoryRestore(active: boolean): void {
    historyRestoreActive = active;
}

/** Resets history-restore tracking between Vitest runs. */
export function resetFlashToastsForTests(): void {
    historyRestoreActive = false;
}

/**
 * Bridges both Inertia v3 top-level `page.flash` (`inertia.flash(...)`) and session-shared
 * `page.props.flash` into Sonner toasts once per unique payload object:
 * - Resets `lastFlashRef` on empty-flash visits.
 * - Uses a module-level `WeakSet` on `nativeFlash`/`propFlash` references so partial/live-prop
 *   reloads never replay an already-shown flash while consecutive identical visits each toast.
 * - Skips stale `propFlash` replays on browser Back/Forward (`popstate`) history restores.
 *
 * Used by both `StudioLayout` and `AuthLayout` so flashed messages (such as session-expired
 * CSRF redirects landing on `/cp/login`) display consistently across every Control Panel view.
 */
export function useFlashToasts(nativeFlash?: SharedFlash, propFlash?: SharedFlash): void {
    const lastFlashRef = React.useRef<string>('');

    React.useEffect(() => {
        const hasNative = hasFlashContent(nativeFlash);
        const hasProp = hasFlashContent(propFlash);

        if (!hasNative && !hasProp) {
            lastFlashRef.current = '';
            return;
        }

        if (hasNative) {
            lastFlashRef.current = flashSignature(nativeFlash);
            dispatchFlashToast(nativeFlash);
        }

        if (hasProp) {
            if (historyRestoreActive) {
                consumedFlashObjects.add(propFlash);
                lastFlashRef.current = flashSignature(propFlash);
                return;
            }
            if (consumedFlashObjects.has(propFlash)) {
                return;
            }
            const propSig = flashSignature(propFlash);
            if (hasNative && propSig === flashSignature(nativeFlash)) {
                consumedFlashObjects.add(propFlash);
                return;
            }
            consumedFlashObjects.add(propFlash);
            lastFlashRef.current = propSig;
            emitFlashPayload(propFlash);
        }
    }, [nativeFlash, propFlash]);
}
