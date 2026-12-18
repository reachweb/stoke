import { createContext, useContext, type ReactNode } from 'react';

interface StudioPortalContextValue {
    container: HTMLElement | null;
    floatingZIndex: number;
}

const DEFAULT_FLOATING_Z_INDEX = 45;

const StudioPortalContext = createContext<StudioPortalContextValue>({
    container: null,
    floatingZIndex: DEFAULT_FLOATING_Z_INDEX,
});

export interface StudioPortalProviderProps {
    container: HTMLElement | null;
    floatingZIndex?: number;
    children: ReactNode;
}

/**
 * Exposes a modal/slideout-local DOM portal anchor (`data-stoke-portal-root`) so nested
 * Radix Popovers, Selects, DropdownMenus, Tooltips, and TipTap floating menus mount inside
 * the active Radix `FocusScope` / `DismissableLayer` subtree (`R4.1 §2.2 Rule 1`).
 */
export function StudioPortalProvider({
    container,
    floatingZIndex = DEFAULT_FLOATING_Z_INDEX,
    children,
}: StudioPortalProviderProps) {
    return (
        <StudioPortalContext.Provider value={{ container, floatingZIndex }}>
            {children}
        </StudioPortalContext.Provider>
    );
}

/**
 * Returns the nearest active Dialog/Slideout portal container, or `document.body` on main pages.
 */
export function useStudioPortalContainer(): HTMLElement | undefined {
    const { container } = useContext(StudioPortalContext);
    if (container) {
        return container;
    }
    return typeof document !== 'undefined' ? document.body : undefined;
}

/**
 * Returns the z-index tier for floating menus inside the current portal context
 * (`45` on main pages, `55 + depth * 20` inside stacked slideouts per `R4.1 §5.2`).
 */
export function useStudioFloatingZIndex(): number {
    return useContext(StudioPortalContext).floatingZIndex;
}

/**
 * Belt-and-suspenders guard for Radix Dialog/Sheet `onPointerDownOutside`,
 * `onInteractOutside`, and `onFocusOutside` (`R4.1 §2.2 Rule 2`).
 */
export function isFloatingOverlayTarget(event: Event): boolean {
    const customEvent = event as CustomEvent<{ originalEvent?: Event }>;
    const target = customEvent.detail?.originalEvent?.target ?? event.target;
    return target instanceof Element && Boolean(target.closest('[data-stoke-floating-overlay]'));
}
