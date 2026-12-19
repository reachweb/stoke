import { act, fireEvent, render, renderHook, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { CommandPalette } from '@/components/studio/CommandPalette';
import {
    resetSaveScopeRegistryForTest,
    useHotkeys,
    useSaveScope,
} from '@/hooks/useHotkeys';
import type { SharedPageProps } from '@/types/inertia';

const mockVisit = vi.fn();
const mockToast = vi.fn();

const sharedProps: SharedPageProps = {
    brand: { name: 'Stoke', accentHex: '#1B1B1F', cpPrefix: '/cp', version: '0.1.0' },
    auth: {
        user: {
            id: 1,
            name: 'Theo Brennan',
            email: 'theo@fieldnotes.dev',
            initials: 'TB',
            isSuperAdmin: true,
            roles: ['Admin'],
            primaryRole: 'Admin',
            permissions: ['*'],
        },
    },
    nav: {
        collections: [{ handle: 'articles', title: 'Articles', entryCount: 42 }],
        taxonomies: [],
        globals: [],
        navigationsCount: 2,
        assetsCount: 218,
        git: { enabled: true, branch: 'main', ahead: 2, syncedLabel: 'synced 2m ago' },
    },
    sites: [],
    activeSite: {
        handle: 'default',
        name: 'Fieldnotes Journal',
        locale: 'en',
        urlPrefix: '/',
        domain: 'fieldnotes.dev',
        monogram: 'FF',
        isDefault: true,
    },
    flash: {},
    aiPendingCount: 3,
    errors: {},
};

vi.mock('@inertiajs/react', () => ({
    usePage: () => ({ props: sharedProps }),
    router: {
        visit: (...args: unknown[]) => mockVisit(...args),
    },
}));

vi.mock('sonner', () => ({
    toast: (...args: unknown[]) => mockToast(...args),
}));

describe('T4.4 CommandPalette & Debounced Search', () => {
    beforeEach(() => {
        window.localStorage.clear();
        mockVisit.mockReset();
        mockToast.mockReset();
    });

    afterEach(() => {
        vi.restoreAllMocks();
    });

    it('fetches debounced /cp/api/search results, renders grouped hits, and navigates on Enter', async () => {
        const fetchMock = vi.fn().mockResolvedValue({
            ok: true,
            json: async () => ({
                query: 'foc',
                tookMs: 1.4,
                entries: [
                    {
                        id: '01JFA0001',
                        title: 'A practical guide to image focal points',
                        slug: 'image-focal-points',
                        collection: 'articles',
                        collectionTitle: 'Articles',
                        status: 'published',
                        url: '/cp/collections/articles/entries/01JFA0001',
                    },
                ],
                collections: [],
                blueprints: [],
                assets: [
                    {
                        path: 'hero-focal-demo.jpg',
                        filename: 'hero-focal-demo.jpg',
                        dimensions: '2400×1350',
                        sizeLabel: '412 KB',
                        url: '/cp/assets?select=hero-focal-demo.jpg',
                    },
                ],
                actions: [
                    {
                        id: 'edit-focal-point',
                        title: 'Edit focal point…',
                        icon: 'crosshair',
                        shortcut: null,
                        url: '/cp/assets',
                    },
                    {
                        id: 'create-articles',
                        title: 'Create Article',
                        icon: 'plus',
                        shortcut: '⌘N',
                        url: '/cp/collections/articles/create',
                    },
                ],
            }),
        });
        vi.stubGlobal('fetch', fetchMock);

        const onOpenChange = vi.fn();
        render(<CommandPalette open onOpenChange={onOpenChange} />);

        const input = screen.getByRole('combobox');
        fireEvent.change(input, { target: { value: 'foc' } });

        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledWith(
                '/cp/api/search?q=foc',
                expect.objectContaining({
                    credentials: 'same-origin',
                }),
            );
        });

        expect(await screen.findByText('Entries')).toBeInTheDocument();
        expect(screen.getByText('Assets')).toBeInTheDocument();
        expect(screen.getByText('Actions')).toBeInTheDocument();
        expect(screen.getByText('2400×1350 · 412 KB')).toBeInTheDocument();
        expect(screen.getByText('Create Article')).toBeInTheDocument();

        // Highlighted marks exist safely inside the rendered result row
        const marks = document.querySelectorAll('mark');
        expect(marks.length).toBeGreaterThan(0);

        // Pressing Enter activates the first selected entry and closes the palette
        fireEvent.keyDown(input, { key: 'Enter' });

        expect(mockVisit).toHaveBeenCalledWith('/cp/collections/articles/entries/01JFA0001');
        expect(onOpenChange).toHaveBeenCalledWith(false);
    });

    it('closes when pressing Escape', () => {
        const onOpenChange = vi.fn();
        render(<CommandPalette open onOpenChange={onOpenChange} />);

        fireEvent.keyDown(window, { key: 'Escape' });
        expect(onOpenChange).toHaveBeenCalledWith(false);
    });

    it('falls back cleanly to an image icon when an asset thumbnail fails to load', async () => {
        const fetchMock = vi.fn().mockResolvedValue({
            ok: true,
            json: async () => ({
                query: 'broken',
                tookMs: 0.9,
                entries: [],
                collections: [],
                blueprints: [],
                assets: [
                    {
                        path: 'broken.jpg',
                        filename: 'broken.jpg',
                        dimensions: '1200×800',
                        sizeLabel: '120 KB',
                        thumbUrl: '/img/thumb/broken.jpg?sig=bad',
                        url: '/cp/assets?select=broken.jpg',
                    },
                ],
                actions: [],
            }),
        });
        vi.stubGlobal('fetch', fetchMock);

        render(<CommandPalette open onOpenChange={vi.fn()} />);

        const input = screen.getByRole('combobox');
        fireEvent.change(input, { target: { value: 'broken' } });

        const img = await waitFor(() => {
            const el = document.querySelector('img[src="/img/thumb/broken.jpg?sig=bad"]');
            expect(el).not.toBeNull();
            return el as HTMLImageElement;
        });

        fireEvent.error(img);
        await waitFor(() => {
            expect(document.querySelector('img[src="/img/thumb/broken.jpg?sig=bad"]')).toBeNull();
        });
    });
});

describe('T4.4 useHotkeys & LIFO SaveScopeRegistry', () => {
    beforeEach(() => {
        resetSaveScopeRegistryForTest();
        mockToast.mockReset();
    });

    it('dispatches Cmd+S strictly to highest-priority SlideoutDrawer over main editor and suppresses browser save inside inputs', () => {
        const mainSave = vi.fn();
        const slideoutSave = vi.fn();

        const mainHook = renderHook(() =>
            useSaveScope({
                scopeId: 'entry-editor',
                priority: 0,
                isDirty: true,
                onSave: mainSave,
            }),
        );

        const slideoutHook = renderHook(() =>
            useSaveScope({
                scopeId: 'author-slideout',
                priority: 10,
                isDirty: true,
                onSave: slideoutSave,
            }),
        );

        // Create and focus a real <input> to prove Cmd+S still fires and prevents default.
        const input = document.createElement('input');
        document.body.appendChild(input);
        input.focus();

        const ev1 = new KeyboardEvent('keydown', {
            key: 's',
            metaKey: true,
            bubbles: true,
            cancelable: true,
        });
        input.dispatchEvent(ev1);

        expect(ev1.defaultPrevented).toBe(true);
        expect(slideoutSave).toHaveBeenCalledTimes(1);
        expect(mainSave).not.toHaveBeenCalled();

        // Unmount the slideout -> Cmd+S now dispatches to main editor.
        act(() => {
            slideoutHook.unmount();
        });

        const ev2 = new KeyboardEvent('keydown', {
            key: 's',
            ctrlKey: true,
            bubbles: true,
            cancelable: true,
        });
        window.dispatchEvent(ev2);

        expect(ev2.defaultPrevented).toBe(true);
        expect(mainSave).toHaveBeenCalledTimes(1);

        mainHook.unmount();
        input.remove();
    });

    it('shows subtle toast when Cmd+S fires on a clean save scope', () => {
        const onSave = vi.fn();
        const hook = renderHook(() =>
            useSaveScope({
                scopeId: 'clean-editor',
                priority: 0,
                isDirty: false,
                onSave,
            }),
        );

        window.dispatchEvent(
            new KeyboardEvent('keydown', { key: 's', metaKey: true, cancelable: true }),
        );

        expect(onSave).not.toHaveBeenCalled();
        expect(mockToast).toHaveBeenCalledWith('All changes saved');
        hook.unmount();
    });

    it('handles Cmd+K, Cmd+Shift+P, Cmd+\\, and G then C chords (ignoring chords inside inputs)', () => {
        const onOpenCommandPalette = vi.fn();
        const onTogglePreview = vi.fn();
        const onToggleInspector = vi.fn();
        const onGoToCollections = vi.fn();

        const hook = renderHook(() =>
            useHotkeys({
                onOpenCommandPalette,
                onTogglePreview,
                onToggleInspector,
                onGoToCollections,
            }),
        );

        window.dispatchEvent(new KeyboardEvent('keydown', { key: 'k', metaKey: true, cancelable: true }));
        expect(onOpenCommandPalette).toHaveBeenCalledTimes(1);

        window.dispatchEvent(
            new KeyboardEvent('keydown', { key: 'p', metaKey: true, shiftKey: true, cancelable: true }),
        );
        expect(onTogglePreview).toHaveBeenCalledTimes(1);

        window.dispatchEvent(new KeyboardEvent('keydown', { key: '\\', metaKey: true, cancelable: true }));
        expect(onToggleInspector).toHaveBeenCalledTimes(1);

        // Two-key chord `G` then `C` on document body fires navigation
        window.dispatchEvent(new KeyboardEvent('keydown', { key: 'g', cancelable: true }));
        window.dispatchEvent(new KeyboardEvent('keydown', { key: 'c', cancelable: true }));
        expect(onGoToCollections).toHaveBeenCalledTimes(1);

        // Inside an <input>, `G` then `C` must NOT trigger navigation
        const input = document.createElement('input');
        document.body.appendChild(input);
        input.dispatchEvent(new KeyboardEvent('keydown', { key: 'g', bubbles: true, cancelable: true }));
        input.dispatchEvent(new KeyboardEvent('keydown', { key: 'c', bubbles: true, cancelable: true }));
        expect(onGoToCollections).toHaveBeenCalledTimes(1);

        input.remove();
        hook.unmount();
    });
});
