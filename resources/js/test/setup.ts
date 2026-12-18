import '@testing-library/jest-dom/vitest';

if (typeof window !== 'undefined') {
    if (!window.matchMedia) {
        Object.defineProperty(window, 'matchMedia', {
            writable: true,
            configurable: true,
            value: (query: string) => ({
                matches: false,
                media: query,
                onchange: null,
                addEventListener: () => {},
                removeEventListener: () => {},
                addListener: () => {},
                removeListener: () => {},
                dispatchEvent: () => false,
            }),
        });
    }

    if (!window.ResizeObserver) {
        window.ResizeObserver = class ResizeObserver {
            observe(): void {}
            unobserve(): void {}
            disconnect(): void {}
        };
    }

    if (!Element.prototype.scrollIntoView) {
        Element.prototype.scrollIntoView = () => {};
    }

    if (!Element.prototype.hasPointerCapture) {
        Element.prototype.hasPointerCapture = () => false;
    }

    if (!Element.prototype.releasePointerCapture) {
        Element.prototype.releasePointerCapture = () => {};
    }

    // ProseMirror / TipTap v3 & Floating UI geometry shims for jsdom.
    if (typeof Range !== 'undefined') {
        if (!Range.prototype.getClientRects) {
            Range.prototype.getClientRects = () =>
                ({
                    length: 0,
                    item: () => null,
                    [Symbol.iterator]: function* () {},
                }) as unknown as DOMRectList;
        }
        if (!Range.prototype.getBoundingClientRect) {
            Range.prototype.getBoundingClientRect = () => new DOMRect(0, 0, 0, 0);
        }
    }

    if (typeof document !== 'undefined' && !document.elementFromPoint) {
        document.elementFromPoint = () => null;
    }
}
