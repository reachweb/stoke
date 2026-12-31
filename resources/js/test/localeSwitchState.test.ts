import * as React from 'react';
import { act, render } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const routerMock = vi.hoisted(() => ({
    visit: vi.fn(),
}));

vi.mock('@inertiajs/react', () => ({
    router: routerMock,
}));

import { useRestoreViewportScroll } from '@/hooks/useRestoreViewportScroll';
import {
    capturePendingInertiaVisit,
    clearEntryViewportSnapshot,
    clearEntryViewportSnapshotIfSame,
    clearGlobalViewportSnapshot,
    clearGlobalViewportSnapshotIfSame,
    isPlainPrimaryClick,
    peekEntryViewportSnapshot,
    peekGlobalViewportSnapshot,
    replayPendingInertiaVisit,
    resolveEntryClusterRootId,
    saveEntryViewportSnapshot,
    saveGlobalViewportSnapshot,
} from '@/lib/localeSwitchState';
import type { EntryLocale } from '@/types/blueprint';

describe('localeSwitchState & useRestoreViewportScroll', () => {
    beforeEach(() => {
        clearEntryViewportSnapshot();
        clearGlobalViewportSnapshot();
        window.sessionStorage.clear();
        routerMock.visit.mockReset();
        vi.useRealTimers();
    });

    afterEach(() => {
        clearEntryViewportSnapshot();
        clearGlobalViewportSnapshot();
        window.sessionStorage.clear();
        vi.useRealTimers();
    });

    it('resolves the canonical cluster root ID across origin, localized, and chained entries', () => {
        const locales: EntryLocale[] = [
            {
                site: 'el',
                code: 'EL',
                name: 'Συλλαμπούμ',
                locale: 'el',
                entryId: '01EL',
                status: 'published',
                editUrl: '/cp/collections/pages/entries/01EL',
                isOrigin: true,
                isCurrent: false,
            },
            {
                site: 'en',
                code: 'EN',
                name: 'Syllaboom',
                locale: 'en',
                entryId: '01EN',
                status: 'published',
                editUrl: '/cp/collections/pages/entries/01EN',
                isOrigin: false,
                isCurrent: true,
            },
        ];

        expect(
            resolveEntryClusterRootId(
                { id: '01EN', originId: '01EL' },
                locales,
                { originEntryId: '01ROOT' },
            ),
        ).toBe('01ROOT');
        expect(resolveEntryClusterRootId({ id: '01EN', originId: '01EL' }, locales, null)).toBe(
            '01EL',
        );
        expect(resolveEntryClusterRootId({ id: '01EL', originId: null }, locales, null)).toBe(
            '01EL',
        );
        expect(resolveEntryClusterRootId({ id: '01SOLO', originId: null }, [], null)).toBe(
            '01SOLO',
        );
        expect(resolveEntryClusterRootId({ id: null, originId: null }, [], null)).toBeNull();
    });

    it('supports StrictMode double-peek and only clears matching snapshot tokens', () => {
        const first = saveEntryViewportSnapshot({
            collection: 'pages',
            clusterRootId: '01EL',
            targetEntryId: '01EN',
            targetSite: 'en',
            activeTab: 'features',
            canvasScrollTop: 520,
            canvasScrollLeft: 0,
            inspectorScrollTop: 140,
            splitDetailsScrollTop: 0,
            windowScrollX: 0,
            windowScrollY: 0,
            splitPreviewOpen: false,
            splitDetailsOpen: false,
            focusMode: false,
        });

        const peek1 = peekEntryViewportSnapshot({
            collection: 'pages',
            clusterRootId: '01EL',
            entryId: '01EN',
            site: 'en',
        });
        const peek2 = peekEntryViewportSnapshot({
            collection: 'pages',
            clusterRootId: '01EL',
            entryId: '01EN',
            site: 'en',
        });
        expect(peek1?.token).toBe(first.token);
        expect(peek2?.token).toBe(first.token);

        expect(
            peekEntryViewportSnapshot({
                collection: 'articles',
                clusterRootId: '01EL',
                entryId: '01EN',
                site: 'en',
            }),
        ).toBeNull();
        expect(
            peekEntryViewportSnapshot({
                collection: 'pages',
                clusterRootId: '01OTHER',
                entryId: '01EN',
                site: 'en',
            }),
        ).toBeNull();
        expect(
            peekEntryViewportSnapshot({
                collection: 'pages',
                clusterRootId: '01EL',
                entryId: '01DE',
                site: 'en',
            }),
        ).toBeNull();
        expect(
            peekEntryViewportSnapshot({
                collection: 'pages',
                clusterRootId: '01EL',
                entryId: '01EN',
                site: 'fr',
            }),
        ).toBeNull();

        const second = saveEntryViewportSnapshot({
            collection: 'pages',
            clusterRootId: '01EL',
            targetEntryId: '01EL',
            targetSite: 'el',
            activeTab: 'seo',
            canvasScrollTop: 120,
            canvasScrollLeft: 0,
            inspectorScrollTop: 80,
            splitDetailsScrollTop: 0,
            windowScrollX: 0,
            windowScrollY: 0,
            splitPreviewOpen: false,
            splitDetailsOpen: false,
            focusMode: false,
        });

        clearEntryViewportSnapshotIfSame(first);
        expect(
            peekEntryViewportSnapshot({
                collection: 'pages',
                clusterRootId: '01EL',
                entryId: '01EL',
                site: 'el',
            })?.token,
        ).toBe(second.token);

        clearEntryViewportSnapshotIfSame(second);
        expect(
            peekEntryViewportSnapshot({
                collection: 'pages',
                clusterRootId: '01EL',
                entryId: '01EL',
                site: 'el',
            }),
        ).toBeNull();
    });

    it('discards malformed or outdated sessionStorage snapshots cleanly', () => {
        window.sessionStorage.setItem(
            'stoke:locale-switch:entry-viewport',
            JSON.stringify({
                token: 'corrupt',
                savedAt: Date.now(),
                collection: 'pages',
                clusterRootId: '01EL',
                canvasScrollTop: 'not-a-number',
            }),
        );
        expect(
            peekEntryViewportSnapshot({
                collection: 'pages',
                clusterRootId: '01EL',
                entryId: '01EN',
                site: 'en',
            }),
        ).toBeNull();
        expect(window.sessionStorage.getItem('stoke:locale-switch:entry-viewport')).toBeNull();

        window.sessionStorage.setItem(
            'stoke:locale-switch:global-viewport',
            JSON.stringify({
                token: 'corrupt-global',
                savedAt: Date.now(),
                handle: 'site',
                targetSite: 'en',
                mainScrollTop: null,
            }),
        );
        expect(peekGlobalViewportSnapshot({ handle: 'site', site: 'en' })).toBeNull();
        expect(window.sessionStorage.getItem('stoke:locale-switch:global-viewport')).toBeNull();
    });

    it('expires stale entry and global snapshots after TTL', () => {
        vi.useFakeTimers();
        vi.setSystemTime(new Date('2026-12-31T10:00:00Z'));

        saveEntryViewportSnapshot({
            collection: 'pages',
            clusterRootId: '01EL',
            targetEntryId: '01EN',
            targetSite: 'en',
            activeTab: 'seo',
            canvasScrollTop: 300,
            canvasScrollLeft: 0,
            inspectorScrollTop: 100,
            splitDetailsScrollTop: 0,
            windowScrollX: 0,
            windowScrollY: 0,
            splitPreviewOpen: false,
            splitDetailsOpen: false,
            focusMode: false,
        });

        const globalSnap = saveGlobalViewportSnapshot({
            handle: 'site',
            targetSite: 'en',
            activeTab: 'seo',
            mainScrollTop: 220,
            mainScrollLeft: 0,
            windowScrollX: 0,
            windowScrollY: 0,
        });

        expect(peekGlobalViewportSnapshot({ handle: 'site', site: 'en' })?.token).toBe(
            globalSnap.token,
        );
        expect(peekGlobalViewportSnapshot({ handle: 'other', site: 'en' })).toBeNull();

        vi.advanceTimersByTime(31_000);

        expect(
            peekEntryViewportSnapshot({
                collection: 'pages',
                clusterRootId: '01EL',
                entryId: '01EN',
                site: 'en',
            }),
        ).toBeNull();
        expect(peekGlobalViewportSnapshot({ handle: 'site', site: 'en' })).toBeNull();
    });

    it('clears global snapshot only when tokens match', () => {
        const first = saveGlobalViewportSnapshot({
            handle: 'site',
            targetSite: 'en',
            activeTab: 'seo',
            mainScrollTop: 100,
            mainScrollLeft: 0,
            windowScrollX: 0,
            windowScrollY: 0,
        });
        const second = saveGlobalViewportSnapshot({
            handle: 'site',
            targetSite: 'el',
            activeTab: 'identity',
            mainScrollTop: 50,
            mainScrollLeft: 0,
            windowScrollX: 0,
            windowScrollY: 0,
        });

        clearGlobalViewportSnapshotIfSame(first);
        expect(peekGlobalViewportSnapshot({ handle: 'site', site: 'el' })?.token).toBe(
            second.token,
        );
        clearGlobalViewportSnapshotIfSame(second);
        expect(peekGlobalViewportSnapshot({ handle: 'site', site: 'el' })).toBeNull();
    });

    it('identifies plain unmodified left-button clicks accurately', () => {
        const base = {
            defaultPrevented: false,
            button: 0,
            metaKey: false,
            ctrlKey: false,
            shiftKey: false,
            altKey: false,
        } as unknown as React.MouseEvent;

        expect(isPlainPrimaryClick(base)).toBe(true);
        expect(isPlainPrimaryClick({ ...base, defaultPrevented: true } as React.MouseEvent)).toBe(
            false,
        );
        expect(isPlainPrimaryClick({ ...base, button: 1 } as React.MouseEvent)).toBe(false);
        expect(isPlainPrimaryClick({ ...base, metaKey: true } as React.MouseEvent)).toBe(false);
        expect(isPlainPrimaryClick({ ...base, ctrlKey: true } as React.MouseEvent)).toBe(false);
        expect(isPlainPrimaryClick({ ...base, shiftKey: true } as React.MouseEvent)).toBe(false);
        expect(isPlainPrimaryClick({ ...base, altKey: true } as React.MouseEvent)).toBe(false);
    });

    it('captures and replays both GET and POST Inertia visits with method, data, and scroll/state options', () => {
        const onFinish = vi.fn();

        const getPending = capturePendingInertiaVisit({
            url: new URL('http://localhost/cp/collections/pages/entries/01EN'),
            method: 'get',
            preserveScroll: true,
        });
        replayPendingInertiaVisit(getPending, onFinish);
        expect(routerMock.visit).toHaveBeenLastCalledWith(
            'http://localhost/cp/collections/pages/entries/01EN',
            { preserveScroll: true, onFinish },
        );

        const postPending = capturePendingInertiaVisit({
            url: new URL('http://localhost/cp/sites/switch'),
            method: 'post',
            data: { site: 'de' },
            preserveScroll: true,
            preserveState: false,
        });
        replayPendingInertiaVisit(postPending, onFinish);
        expect(routerMock.visit).toHaveBeenLastCalledWith('http://localhost/cp/sites/switch', {
            method: 'post',
            data: { site: 'de' },
            preserveScroll: true,
            preserveState: false,
            onFinish,
        });
    });

    it('stops deferred scroll re-application when user input occurs during RAF frames', () => {
        const rafQueue: FrameRequestCallback[] = [];
        vi.spyOn(window, 'requestAnimationFrame').mockImplementation((cb) => {
            rafQueue.push(cb);
            return rafQueue.length;
        });
        vi.spyOn(window, 'cancelAnimationFrame').mockImplementation(() => {});

        const applyScroll = vi.fn();
        const clearIfSame = vi.fn();
        const clearStale = vi.fn();
        const snap = { top: 400 };

        function Harness() {
            useRestoreViewportScroll(snap, applyScroll, clearIfSame, clearStale);
            return null;
        }

        render(React.createElement(Harness));
        expect(applyScroll).toHaveBeenCalledTimes(1);
        expect(rafQueue).toHaveLength(1);

        // User scrolls manually before RAF1 runs; deferred re-apply must not overwrite their scroll.
        act(() => {
            window.dispatchEvent(new Event('wheel'));
            rafQueue.shift()?.(16);
        });

        expect(applyScroll).toHaveBeenCalledTimes(1);
        expect(clearIfSame).toHaveBeenCalledWith(snap);
    });

    it('preserves the snapshot across React StrictMode remounts and clears on real unmount before RAF fires', async () => {
        const rafQueue: FrameRequestCallback[] = [];
        vi.spyOn(window, 'requestAnimationFrame').mockImplementation((cb) => {
            rafQueue.push(cb);
            return rafQueue.length;
        });
        vi.spyOn(window, 'cancelAnimationFrame').mockImplementation(() => {});

        const applyScroll = vi.fn();
        const clearIfSame = vi.fn();
        const clearStale = vi.fn();
        const snap = { top: 250 };

        function Harness() {
            useRestoreViewportScroll(snap, applyScroll, clearIfSame, clearStale);
            return null;
        }

        const view = render(
            React.createElement(React.StrictMode, null, React.createElement(Harness)),
        );

        // Microtask after StrictMode synthetic mount -> cleanup -> remount must NOT clear snap.
        await Promise.resolve();
        expect(clearIfSame).not.toHaveBeenCalled();

        // Real unmount before RAF fires schedules microtask cleanup so snap never leaks.
        view.unmount();
        await Promise.resolve();
        expect(clearIfSame).toHaveBeenCalledTimes(1);
        expect(clearIfSame).toHaveBeenCalledWith(snap);
    });
});
