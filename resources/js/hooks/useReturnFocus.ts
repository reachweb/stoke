import * as React from 'react';

/**
 * Focus return for dialogs opened without a Radix `Trigger`: remember the control that opened the
 * dialog, then pass `onCloseAutoFocus` to its content. Take the control from the click event, since
 * Safari doesn't focus clicked buttons and a menu item is gone once its menu closes.
 *
 * `getFallback` finds another control when the opener is gone by the time the dialog closes.
 */
export function useReturnFocus(getFallback?: () => HTMLElement | null | undefined) {
    const openerRef = React.useRef<HTMLElement | null>(null);
    const getFallbackRef = React.useRef(getFallback);
    getFallbackRef.current = getFallback;

    const setOpener = React.useCallback((element: HTMLElement | null | undefined) => {
        openerRef.current = element ?? null;
    }, []);

    const onCloseAutoFocus = React.useCallback((event: Event) => {
        event.preventDefault();
        const opener = openerRef.current;
        const usable = opener?.isConnected && opener !== document.body;
        (usable ? opener : getFallbackRef.current?.())?.focus();
    }, []);

    return { setOpener, onCloseAutoFocus };
}
