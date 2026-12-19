/**
 * Flicker-free `Idiomorph` (`idiomorph@^0.8.0`) live preview iframe morphing bridge (`R5.1 §1.5`, `T5.2`).
 *
 * Parses incoming HTML via `DOMParser`, compares `<head>` layout/script/stylesheet fingerprints,
 * and either morphs the same-origin iframe document in place (preserving window scroll, nested
 * overflow containers, CSS transitions, and media playback) or cleanly delegates to a
 * scroll-restoring full reload when layout or `<script>` resources change.
 */

import { Idiomorph } from 'idiomorph';

export type PreviewMorphFallbackReason =
    | 'initial'
    | 'script_changed'
    | 'stylesheet_changed'
    | 'layout_changed'
    | 'morph_error';

export interface PreviewMorphResult {
    mode: 'morphed' | 'reloaded';
    reason?: PreviewMorphFallbackReason;
}

export interface HeadFingerprint {
    scripts: string;
    styles: string;
    layout: string;
}

function escapeSelectorAttr(value: string): string {
    if (typeof CSS !== 'undefined' && typeof CSS.escape === 'function') {
        return CSS.escape(value);
    }
    return value.replace(/["\\]/g, '\\$&');
}

/**
 * Extracts a deterministic fingerprint of `<script>` tags, stylesheet `<link>` tags, and
 * `data-stoke-layout` attribute on `<html>` so layout/resource changes trigger a clean reload
 * instead of stale script state.
 */
export function fingerprintHead(doc: Document): HeadFingerprint {
    const scripts = Array.from(doc.querySelectorAll('script'))
        .map(
            (s) =>
                `${s.getAttribute('type') ?? ''}|${s.getAttribute('src') ?? ''}|${s.textContent?.length ?? 0}`,
        )
        .join('\n');
    const styles = Array.from(doc.querySelectorAll('link[rel~="stylesheet"]'))
        .map((l) => l.getAttribute('href') ?? '')
        .sort()
        .join('\n');
    const layout = doc.documentElement?.getAttribute('data-stoke-layout') ?? '';
    return { scripts, styles, layout };
}

function restoreWindowScroll(win: Window, left: number, top: number): void {
    if (typeof win.scrollTo !== 'function') {
        return;
    }
    try {
        win.scrollTo({ left, top, behavior: 'instant' });
    } catch {
        try {
            win.scrollTo(left, top);
        } catch {
            // Ignore scroll errors in non-visual test environments (e.g. JSDOM).
        }
    }
}

/**
 * Applies `incomingHtml` to a same-origin preview `<iframe>` via `Idiomorph.morph`, or invokes
 * `reloadWithScrollRestore(scrollX, scrollY)` when a full document reload is required.
 */
export function morphPreviewIframe(
    iframe: HTMLIFrameElement,
    incomingHtml: string,
    reloadWithScrollRestore: (scrollX: number, scrollY: number) => void,
): PreviewMorphResult {
    const win = iframe.contentWindow;
    const doc = iframe.contentDocument;

    if (
        !win ||
        !doc ||
        !doc.documentElement ||
        doc.readyState !== 'complete' ||
        doc.location?.href === 'about:blank'
    ) {
        reloadWithScrollRestore(0, 0);
        return { mode: 'reloaded', reason: 'initial' };
    }

    const scrollX = win.scrollX ?? 0;
    const scrollY = win.scrollY ?? 0;
    const parsed = new DOMParser().parseFromString(incomingHtml, 'text/html');
    const currentFp = fingerprintHead(doc);
    const nextFp = fingerprintHead(parsed);

    if (currentFp.layout !== nextFp.layout) {
        reloadWithScrollRestore(scrollX, scrollY);
        return { mode: 'reloaded', reason: 'layout_changed' };
    }
    if (currentFp.scripts !== nextFp.scripts) {
        reloadWithScrollRestore(scrollX, scrollY);
        return { mode: 'reloaded', reason: 'script_changed' };
    }
    if (currentFp.styles !== nextFp.styles) {
        reloadWithScrollRestore(scrollX, scrollY);
        return { mode: 'reloaded', reason: 'stylesheet_changed' };
    }

    // Snapshot inner overflow scroll containers keyed by `data-preview-scroll-key` or `id`.
    const nestedScrolls = new Map<string, { top: number; left: number }>();
    doc.querySelectorAll<HTMLElement>('[id], [data-preview-scroll-key]').forEach((el) => {
        if (el.scrollTop > 0 || el.scrollLeft > 0) {
            const scrollKey = el.getAttribute('data-preview-scroll-key');
            const key = scrollKey ? `key:${scrollKey}` : `id:${el.id}`;
            nestedScrolls.set(key, { top: el.scrollTop, left: el.scrollLeft });
        }
    });

    try {
        Idiomorph.morph(doc.documentElement, incomingHtml, {
            morphStyle: 'outerHTML',
            ignoreActiveValue: true,
            head: {
                style: 'merge',
                shouldReAppend: () => false,
                shouldPreserve: (elt: Element) =>
                    elt.hasAttribute('data-stoke-preview-preserve'),
            },
            callbacks: {
                // Never inject or execute new `<script>` nodes during a live DOM morph.
                beforeNodeAdded: (node: Node) => node.nodeName.toUpperCase() !== 'SCRIPT',
                // Preserve loaded `<video>` / `<audio>` playback state when `src` is unchanged.
                beforeNodeMorphed: (oldNode: Node, newNode: Node) => {
                    if (oldNode.nodeType !== 1 || newNode.nodeType !== 1) {
                        return true;
                    }
                    const oldElt = oldNode as Element;
                    const newElt = newNode as Element;
                    const tag = oldElt.tagName.toUpperCase();
                    if (
                        (tag === 'VIDEO' || tag === 'AUDIO') &&
                        oldElt.getAttribute('src') === newElt.getAttribute('src')
                    ) {
                        return false;
                    }
                    return true;
                },
            },
        });

        restoreWindowScroll(win, scrollX, scrollY);
        nestedScrolls.forEach(({ top, left }, key) => {
            const selector = key.startsWith('id:')
                ? `[id="${escapeSelectorAttr(key.slice(3))}"]`
                : `[data-preview-scroll-key="${escapeSelectorAttr(key.slice(4))}"]`;
            const target = doc.querySelector<HTMLElement>(selector);
            if (target) {
                target.scrollTop = top;
                target.scrollLeft = left;
            }
        });

        return { mode: 'morphed' };
    } catch {
        reloadWithScrollRestore(scrollX, scrollY);
        return { mode: 'reloaded', reason: 'morph_error' };
    }
}
