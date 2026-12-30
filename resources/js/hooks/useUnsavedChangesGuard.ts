import * as React from 'react';
import { router } from '@inertiajs/react';

export interface UnsavedChangesGuardState {
    pendingNavUrl: string | null;
    confirmLeave: () => void;
    cancelLeave: () => void;
    allowNextNavigation: () => void;
}

/**
 * Shared browser `beforeunload` + Inertia `router.on('before')` dirty-navigation guard
 * (matching `Blueprints/Edit.tsx`), preventing silent loss of unsaved form changes when
 * switching workspace tabs or leaving the page.
 */
export function useUnsavedChangesGuard(isDirty: boolean): UnsavedChangesGuardState {
    const [pendingNavUrl, setPendingNavUrl] = React.useState<string | null>(null);
    const bypassGuardRef = React.useRef(false);

    React.useEffect(() => {
        if (!isDirty) {
            setPendingNavUrl(null);
            return;
        }
        const onBeforeUnload = (e: BeforeUnloadEvent) => {
            if (bypassGuardRef.current) return;
            e.preventDefault();
            e.returnValue = '';
        };
        window.addEventListener('beforeunload', onBeforeUnload);
        const removeInertia =
            typeof router.on === 'function'
                ? router.on('before', (event) => {
                      if (bypassGuardRef.current) return;
                      // Allow same-page partial reloads (e.g. Reverb live refreshes).
                      const targetUrl = event.detail.visit.url.toString();
                      if (event.detail.visit.only && event.detail.visit.only.length > 0) return;
                      event.preventDefault();
                      setPendingNavUrl(targetUrl);
                  })
                : () => {};
        return () => {
            window.removeEventListener('beforeunload', onBeforeUnload);
            removeInertia();
        };
    }, [isDirty]);

    const allowNextNavigation = React.useCallback(() => {
        bypassGuardRef.current = true;
    }, []);

    const confirmLeave = React.useCallback(() => {
        if (!pendingNavUrl) return;
        const target = pendingNavUrl;
        bypassGuardRef.current = true;
        setPendingNavUrl(null);
        router.visit(target);
    }, [pendingNavUrl]);

    const cancelLeave = React.useCallback(() => {
        setPendingNavUrl(null);
    }, []);

    return {
        pendingNavUrl,
        confirmLeave,
        cancelLeave,
        allowNextNavigation,
    };
}
