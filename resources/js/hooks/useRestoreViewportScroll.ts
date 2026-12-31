import * as React from 'react';

// Tracks snapshot references currently owned by a mounted effect so React 19 `<StrictMode>`
// synthetic mount -> cleanup -> remount cycles don't clear the snapshot while a real unmount
// still clears it on the next microtask even if requestAnimationFrame never fired.
const mountedSnapshots = new WeakSet<object>();

/**
 * Restores preserved scroll positions after a locale switch without fighting user input.
 *
 * Applies scroll synchronously in `useLayoutEffect`, re-applies across two animation frames so
 * async layout measurements (e.g., auto-growing textareas or rich editors) settle cleanly, and
 * aborts deferred re-application immediately if the user starts scrolling or interacting.
 */
export function useRestoreViewportScroll<T extends object>(
    snapshot: T | null,
    applyScroll: (snapshot: T) => void,
    clearIfSame: (snapshot: T) => void,
    clearStale: () => void,
): void {
    const applyRef = React.useRef(applyScroll);
    applyRef.current = applyScroll;
    const clearIfSameRef = React.useRef(clearIfSame);
    clearIfSameRef.current = clearIfSame;
    const clearStaleRef = React.useRef(clearStale);
    clearStaleRef.current = clearStale;

    React.useLayoutEffect(() => {
        if (!snapshot) {
            clearStaleRef.current();
            return undefined;
        }

        mountedSnapshots.add(snapshot);
        applyRef.current(snapshot);

        let cancelled = false;
        let userInteracted = false;
        let cleared = false;
        let raf1: number | null = null;
        let raf2: number | null = null;

        const clearOnce = () => {
            if (cleared) return;
            cleared = true;
            clearIfSameRef.current(snapshot);
        };

        const stopOnUserInput = () => {
            userInteracted = true;
            clearOnce();
        };

        const hasWindow = typeof window !== 'undefined';
        if (hasWindow) {
            window.addEventListener('wheel', stopOnUserInput, { passive: true, capture: true });
            window.addEventListener('pointerdown', stopOnUserInput, {
                passive: true,
                capture: true,
            });
            window.addEventListener('touchstart', stopOnUserInput, {
                passive: true,
                capture: true,
            });
        }

        const detachListeners = () => {
            if (!hasWindow) return;
            window.removeEventListener('wheel', stopOnUserInput, { capture: true });
            window.removeEventListener('pointerdown', stopOnUserInput, { capture: true });
            window.removeEventListener('touchstart', stopOnUserInput, { capture: true });
        };

        if (hasWindow && typeof window.requestAnimationFrame === 'function') {
            raf1 = window.requestAnimationFrame(() => {
                if (cancelled || userInteracted) {
                    detachListeners();
                    return;
                }
                applyRef.current(snapshot);
                raf2 = window.requestAnimationFrame(() => {
                    detachListeners();
                    if (cancelled) return;
                    if (!userInteracted) {
                        applyRef.current(snapshot);
                    }
                    clearOnce();
                });
            });
        } else {
            detachListeners();
            clearOnce();
        }

        return () => {
            cancelled = true;
            mountedSnapshots.delete(snapshot);
            detachListeners();
            if (hasWindow && raf1 !== null) window.cancelAnimationFrame(raf1);
            if (hasWindow && raf2 !== null) window.cancelAnimationFrame(raf2);
            if (!cleared) {
                queueMicrotask(() => {
                    if (!mountedSnapshots.has(snapshot)) {
                        clearOnce();
                    }
                });
            }
        };
    }, [snapshot]);
}
