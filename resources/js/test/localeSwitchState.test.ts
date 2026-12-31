import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
    clearEntryViewportSnapshot,
    clearEntryViewportSnapshotIfSame,
    clearGlobalViewportSnapshot,
    clearGlobalViewportSnapshotIfSame,
    peekEntryViewportSnapshot,
    peekGlobalViewportSnapshot,
    resolveEntryClusterRootId,
    saveEntryViewportSnapshot,
    saveGlobalViewportSnapshot,
} from '@/lib/localeSwitchState';
import type { EntryLocale } from '@/types/blueprint';

describe('localeSwitchState', () => {
    beforeEach(() => {
        clearEntryViewportSnapshot();
        clearGlobalViewportSnapshot();
        window.sessionStorage.clear();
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

        // StrictMode double peek returns the same snapshot twice without clearing it.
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

        // Non-matching collection, cluster, entryId, or site returns null.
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

        // Saving a newer snapshot prevents clearing the newer one via the stale token.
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
});
