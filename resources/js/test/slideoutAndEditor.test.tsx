import * as React from 'react';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { SlideoutStackHost } from '@/components/studio/SlideoutDrawer';
import {
    SlideoutStackProvider,
    useSlideoutStack,
} from '@/components/studio/SlideoutStackContext';
import { TooltipProvider } from '@/components/ui/tooltip';
import {
    dispatchSaveShortcut,
    resetSaveScopeRegistryForTest,
    useSaveScope,
} from '@/hooks/useHotkeys';
import EntriesEdit from '@/pages/Entries/Edit';
import type { ElementSummary, EntryEditorPayload } from '@/types/blueprint';
import type { SharedPageProps } from '@/types/inertia';

const mockVisit = vi.fn();
const mockPost = vi.fn();
const mockPut = vi.fn();
const mockDelete = vi.fn();
const mockToastWarning = vi.fn();
const mockToastSuccess = vi.fn();
const mockToastError = vi.fn();

type BeforeListener = (event: {
    preventDefault: () => void;
    detail: { visit: { url: URL; method: string; prefetch?: boolean } };
}) => void;
const beforeListeners = new Set<BeforeListener>();

const sharedProps: SharedPageProps = {
    brand: { name: 'Stoke', accentHex: '#1B1B1F', cpPrefix: '/cp', version: '0.1.0' },
    auth: {
        user: {
            id: 1,
            name: 'Theo Brennan',
            email: 'theo@fieldnotes.dev',
            initials: 'TB',
            isSuperAdmin: true,
            roles: ['admin'],
            primaryRole: 'Admin',
            permissions: ['*'],
        },
    },
    nav: {
        collections: [{ handle: 'articles', title: 'Articles', entryCount: 12 }],
        taxonomies: [{ handle: 'tags', title: 'Tags', termCount: 8 }],
        globals: [],
        navigationsCount: 1,
        assetsCount: 24,
        git: { enabled: true, branch: 'main', ahead: 1, syncedLabel: 'synced 2m ago' },
    },
    sites: [
        {
            handle: 'default',
            name: 'Fieldnotes Journal',
            locale: 'en',
            urlPrefix: '/',
            domain: 'fieldnotes.dev',
            monogram: 'FF',
            isDefault: true,
        },
    ],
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

vi.mock('sonner', () => ({
    toast: Object.assign(vi.fn(), {
        success: (...args: unknown[]) => mockToastSuccess(...args),
        error: (...args: unknown[]) => mockToastError(...args),
        warning: (...args: unknown[]) => mockToastWarning(...args),
    }),
}));

vi.mock('@inertiajs/react', () => ({
    Head: ({ title }: { title?: string }) => <title>{title}</title>,
    Link: ({
        href,
        children,
        preserveScroll,
        ...rest
    }: {
        href: string;
        children: React.ReactNode;
        preserveScroll?: boolean;
        [key: string]: unknown;
    }) => (
        <a href={href} data-preserve-scroll={preserveScroll ? 'true' : undefined} {...rest}>
            {children}
        </a>
    ),
    usePage: () => ({ props: sharedProps, flash: {} }),
    router: {
        visit: (...args: unknown[]) => mockVisit(...args),
        post: (...args: unknown[]) => mockPost(...args),
        put: (...args: unknown[]) => mockPut(...args),
        delete: (...args: unknown[]) => mockDelete(...args),
        reload: vi.fn(),
        on: (event: string, listener: BeforeListener) => {
            if (event === 'before') {
                beforeListeners.add(listener);
                return () => beforeListeners.delete(listener);
            }
            return () => {};
        },
    },
}));

const authorSummary: ElementSummary = {
    id: 'author-1',
    title: 'Elena Vance',
    subtitle: 'Staff Writer',
    slug: 'elena-vance',
    collection: 'authors',
    collectionTitle: 'Authors',
    blueprint: 'author',
    blueprintTitle: 'Author',
    status: 'published',
    initials: 'EV',
    editUrl: '/cp/collections/authors/entries/author-1',
    jsonUrl: '/cp/collections/authors/entries/author-1',
};

const orgSummary: ElementSummary = {
    id: 'org-1',
    title: 'Fieldnotes Press',
    subtitle: 'Editorial Desk',
    slug: 'fieldnotes-press',
    collection: 'organizations',
    collectionTitle: 'Organizations',
    blueprint: 'organization',
    blueprintTitle: 'Organization',
    status: 'published',
    initials: 'FP',
    editUrl: '/cp/collections/organizations/entries/org-1',
    jsonUrl: '/cp/collections/organizations/entries/org-1',
};

function buildArticleEditorProps(): EntryEditorPayload {
    return {
        mode: 'edit',
        collection: {
            handle: 'articles',
            title: 'Articles',
            singularTitle: 'Article',
            route: '/blog/{year}/{slug}',
            dated: true,
            structured: false,
            sortDir: 'desc',
            contentDir: 'content/collections/articles/',
            createUrl: '/cp/collections/articles/create',
            indexUrl: '/cp/collections/articles',
            bulkUrl: '/cp/collections/articles/bulk',
            blueprints: [{ key: 'article', handle: 'article', title: 'Article' }],
            sites: [{ handle: 'default', name: 'Fieldnotes Journal', locale: 'en', code: 'EN' }],
            permissions: { canCreate: true, canEdit: true, canPublish: true, canDelete: true },
        },
        blueprint: {
            key: 'collections/articles/article',
            handle: 'article',
            namespace: 'collections/articles',
            title: 'Article',
            sections: [
                {
                    key: 'main',
                    display: 'Content',
                    placement: 'main',
                    fields: [
                        { handle: 'title', display: 'Title', type: 'text', required: true },
                        { handle: 'body', display: 'Body', type: 'markdown', required: false },
                    ],
                },
                {
                    key: 'seo',
                    display: 'SEO',
                    placement: 'main',
                    fields: [
                        {
                            handle: 'meta_title',
                            display: 'Meta title',
                            type: 'text',
                            validate: [{ rule: 'max_length', value: 60 }],
                        },
                        {
                            handle: 'meta_description',
                            display: 'Meta description',
                            type: 'textarea',
                            validate: [{ rule: 'max_length', value: 160 }],
                        },
                    ],
                },
                {
                    key: 'sidebar',
                    display: 'Meta',
                    placement: 'sidebar',
                    fields: [
                        {
                            handle: 'author',
                            display: 'Author',
                            type: 'entries',
                            isMultiple: false,
                            config: { collections: ['authors'], max_items: 1 },
                        },
                    ],
                },
            ],
        },
        jsonSchema: {
            $schema: 'https://json-schema.org/draft/2020-12/schema',
            type: 'object',
            required: ['title'],
            properties: {
                title: { type: 'string', minLength: 1 },
                body: { type: ['string', 'null'] },
                meta_title: { type: ['string', 'null'], maxLength: 60 },
                meta_description: { type: ['string', 'null'], maxLength: 160 },
                author: { type: ['string', 'null'] },
            },
        },
        entry: {
            id: 'art-1',
            collection: 'articles',
            blueprint: 'article',
            site: 'default',
            slug: 'deploying-zero-js-sites',
            uri: '/blog/2026/deploying-zero-js-sites',
            status: 'in_review',
            publishedAt: '2027-01-06',
            updatedAt: '2026-12-18T10:00:00Z',
            updatedLabel: '12s ago',
            updatedBy: 'Theo Brennan',
            sourcePath: 'content/articles/2026-12-deploying-zero-js-sites.md',
            etag: 'etag-art-1',
            data: {
                title: 'Designing Zero-Latency Editorial Systems in Rust',
                body: 'Every entry lives as Markdown in Git.',
                meta_title: 'Zero-Latency Editorial Systems in Rust | Fieldnotes',
                meta_description: 'Flat-file editorial workflow.',
                author: 'author-1',
            },
            bodyMarkdown: '',
            backlinks: [],
        },
        locales: [
            {
                site: 'default',
                locale: 'en',
                code: 'EN',
                name: 'English',
                isOrigin: true,
                isCurrent: true,
                status: 'published',
                entryId: 'art-1',
                editUrl: '/cp/collections/articles/entries/art-1',
            },
            {
                site: 'fr',
                locale: 'fr',
                code: 'FR',
                name: 'Français',
                isOrigin: false,
                isCurrent: false,
                status: 'draft',
                entryId: 'art-1-fr',
                editUrl: '/cp/collections/articles/entries/art-1-fr',
            },
        ],
        hydratedRelations: {
            entries: { 'author-1': authorSummary },
            terms: {},
        },
        colorPresets: ['#C84E1D', '#047857'],
        submitUrl: '/cp/collections/articles/entries/art-1',
        deleteUrl: '/cp/collections/articles/entries/art-1',
    };
}

function buildSlideoutAuthorPayload(): EntryEditorPayload {
    return {
        mode: 'edit',
        collection: {
            handle: 'authors',
            title: 'Authors',
            singularTitle: 'Author',
            route: '/authors/{slug}',
            dated: false,
            structured: false,
            sortDir: 'asc',
            contentDir: 'content/collections/authors/',
            createUrl: '/cp/collections/authors/create',
            indexUrl: '/cp/collections/authors',
            bulkUrl: '/cp/collections/authors/bulk',
            blueprints: [{ key: 'author', handle: 'author', title: 'Author' }],
            sites: [{ handle: 'default', name: 'Fieldnotes Journal', locale: 'en', code: 'EN' }],
            permissions: { canCreate: true, canEdit: true, canPublish: true, canDelete: true },
        },
        blueprint: {
            key: 'collections/authors/author',
            handle: 'author',
            namespace: 'collections/authors',
            title: 'Author',
            sections: [
                {
                    key: 'main',
                    display: 'Details',
                    placement: 'main',
                    fields: [
                        { handle: 'name', display: 'Name', type: 'text', required: true },
                        { handle: 'role', display: 'Role', type: 'text' },
                        {
                            handle: 'organization',
                            display: 'Organization',
                            type: 'entries',
                            isMultiple: false,
                            config: { collections: ['organizations'], max_items: 1 },
                        },
                    ],
                },
            ],
        },
        jsonSchema: {
            $schema: 'https://json-schema.org/draft/2020-12/schema',
            type: 'object',
            required: ['name'],
            properties: {
                name: { type: 'string', minLength: 1 },
                role: { type: ['string', 'null'] },
                organization: { type: ['string', 'null'] },
            },
        },
        entry: {
            id: 'author-1',
            collection: 'authors',
            blueprint: 'author',
            site: 'default',
            slug: 'elena-vance',
            status: 'published',
            sourcePath: 'content/authors/elena-vance.md',
            etag: 'etag-author-1',
            data: {
                name: 'Elena Vance',
                role: 'Staff Writer',
                organization: 'org-1',
            },
            bodyMarkdown: '',
            backlinks: [],
        },
        locales: [],
        hydratedRelations: {
            entries: { 'org-1': orgSummary },
            terms: {},
        },
        colorPresets: ['#C84E1D'],
        submitUrl: '/cp/collections/authors/entries/author-1',
        deleteUrl: null,
    };
}

function buildSlideoutOrgPayload(): EntryEditorPayload {
    return {
        ...buildSlideoutAuthorPayload(),
        collection: {
            ...buildSlideoutAuthorPayload().collection,
            handle: 'organizations',
            title: 'Organizations',
            singularTitle: 'Organization',
        },
        blueprint: {
            key: 'collections/organizations/organization',
            handle: 'organization',
            namespace: 'collections/organizations',
            title: 'Organization',
            sections: [
                {
                    key: 'main',
                    display: 'Details',
                    placement: 'main',
                    fields: [{ handle: 'name', display: 'Name', type: 'text', required: true }],
                },
            ],
        },
        jsonSchema: {
            $schema: 'https://json-schema.org/draft/2020-12/schema',
            type: 'object',
            required: ['name'],
            properties: {
                name: { type: 'string', minLength: 1 },
            },
        },
        entry: {
            id: 'org-1',
            collection: 'organizations',
            blueprint: 'organization',
            site: 'default',
            slug: 'fieldnotes-press',
            status: 'published',
            sourcePath: 'content/organizations/fieldnotes-press.md',
            etag: 'etag-org-1',
            data: { name: 'Fieldnotes Press' },
            bodyMarkdown: '',
            backlinks: [],
        },
        hydratedRelations: { entries: {}, terms: {} },
        submitUrl: '/cp/collections/organizations/entries/org-1',
    };
}

describe('T4.6 & T4.7 Entries/Edit + Craft 5 Stacked Slideout Editor', () => {
    const originalFetch = globalThis.fetch;

    beforeEach(() => {
        window.localStorage.clear();
        beforeListeners.clear();
        resetSaveScopeRegistryForTest();
        mockVisit.mockReset();
        mockPost.mockReset();
        mockPut.mockReset();
        mockDelete.mockReset();
        mockToastWarning.mockReset();
        mockToastSuccess.mockReset();
        mockToastError.mockReset();
        document.cookie = 'XSRF-TOKEN=test-xsrf-token-123';
    });

    afterEach(() => {
        globalThis.fetch = originalFetch;
    });

    it('supports Ghost display title Enter jump, Focus Mode, SEO Search Result Preview, and dual unsaved-leave guard', async () => {
        render(
            <TooltipProvider>
                <EntriesEdit {...buildArticleEditorProps()} />
            </TooltipProvider>,
        );

        // Borderless display title Enter moves focus to body field instead of inserting newline
        const titleInput = screen.getByLabelText('Title');
        const bodyInput = screen.getByLabelText('Body');
        titleInput.focus();
        fireEvent.keyDown(titleInput, { key: 'Enter' });
        expect(document.activeElement).toBe(bodyInput);

        // Toggle Focus Mode collapses rail and hides Meta Inspector
        expect(screen.getByTestId('entry-meta-inspector')).toBeInTheDocument();
        fireEvent.click(screen.getByRole('button', { name: 'Enter focus mode' }));
        expect(screen.queryByTestId('entry-meta-inspector')).not.toBeInTheDocument();
        expect(screen.getByLabelText('Studio sidebar')).toHaveAttribute('data-rail-collapsed', 'true');

        // Exit Focus Mode restores inspector
        fireEvent.click(screen.getByRole('button', { name: 'Exit focus mode' }));
        expect(screen.getByTestId('entry-meta-inspector')).toBeInTheDocument();

        // SEO tab renders Search & sharing + live Search result preview
        fireEvent.click(screen.getByRole('tab', { name: /SEO/i }));
        expect(screen.getByText('Search & sharing')).toBeInTheDocument();
        expect(screen.getByText('Search result preview')).toBeInTheDocument();

        const metaTitleInput = screen.getByLabelText('Meta title');
        fireEvent.change(metaTitleInput, {
            target: { value: 'Live Preview Title Update' },
        });
        expect(screen.getByText('Live Preview Title Update')).toBeInTheDocument();

        // Unsaved changes indicator appears and Inertia navigation triggers Leave without saving? dialog
        expect(screen.getByText(/unsaved change/i)).toBeInTheDocument();

        const preventDefault = vi.fn();
        act(() => {
            for (const listener of beforeListeners) {
                listener({
                    preventDefault,
                    detail: {
                        visit: {
                            url: new URL('http://localhost/cp/collections/articles'),
                            method: 'get',
                            prefetch: false,
                        },
                    },
                });
            }
        });

        expect(preventDefault).toHaveBeenCalledTimes(1);
        expect(await screen.findByText('Leave without saving?')).toBeInTheDocument();
        expect(screen.getByText('content/articles/2026-12-deploying-zero-js-sites.md')).toBeInTheDocument();

        // Clicking Discard changes proceeds to target URL
        fireEvent.click(screen.getByRole('button', { name: 'Discard changes' }));
        expect(mockVisit).toHaveBeenCalledWith(
            'http://localhost/cp/collections/articles',
            expect.any(Object),
        );
    });

    it('opens Slideout from Author relation card, stacks depth-1 with inert+24px shift, guards unsaved close, routes Cmd+S by priority, and updates parent card on JSON save', async () => {
        const fetchMock = vi.fn().mockImplementation((url: string, init?: RequestInit) => {
            if (url === '/cp/collections/authors/entries/author-1' && (!init?.method || init.method === 'GET')) {
                return Promise.resolve({
                    ok: true,
                    status: 200,
                    json: async () => buildSlideoutAuthorPayload(),
                });
            }
            if (url === '/cp/collections/organizations/entries/org-1' && (!init?.method || init.method === 'GET')) {
                return Promise.resolve({
                    ok: true,
                    status: 200,
                    json: async () => buildSlideoutOrgPayload(),
                });
            }
            if (url === '/cp/collections/authors/entries/author-1' && init?.method === 'PUT') {
                return Promise.resolve({
                    ok: true,
                    status: 200,
                    json: async () => ({
                        ok: true,
                        etag: 'etag-author-2',
                        summary: {
                            ...authorSummary,
                            title: 'Elena Vance-Kerr',
                            subtitle: 'Principal Editor',
                        },
                        message: 'Saved "Elena Vance-Kerr".',
                    }),
                });
            }
            return Promise.resolve({ ok: false, status: 404, json: async () => ({}) });
        });
        globalThis.fetch = fetchMock as unknown as typeof fetch;

        render(
            <TooltipProvider>
                <EntriesEdit {...buildArticleEditorProps()} />
            </TooltipProvider>,
        );

        // Click Author card to open depth-0 SlideoutDrawer
        fireEvent.click(screen.getByRole('button', { name: 'Edit Elena Vance in slideout' }));
        expect(await screen.findByText('Opened from: Articles')).toBeInTheDocument();
        expect(await screen.findByLabelText(/Name/i)).toHaveValue('Elena Vance');

        // Unsaved edits in this layer must survive an entry being stacked on top of it.
        fireEvent.change(screen.getByLabelText(/Name/i), { target: { value: 'Unsaved name' } });
        expect(await screen.findByText('1 unsaved change')).toBeInTheDocument();

        // Open depth-1 stacked SlideoutDrawer for Organization from inside Author slideout
        fireEvent.click(screen.getByRole('button', { name: 'Edit Fieldnotes Press in slideout' }));
        expect(await screen.findByText('2 / 2')).toBeInTheDocument();

        // Underlying depth-0 dialog must be shifted left 24px and marked `inert` (hence hidden from accessibility tree)
        const dialogs = screen.getAllByRole('dialog', { hidden: true });
        expect(dialogs).toHaveLength(2);
        expect(dialogs[0]).toHaveStyle({ transform: 'translateX(-24px)', zIndex: '51' });
        expect(dialogs[0]).toHaveAttribute('inert');
        expect(dialogs[1]).toHaveStyle({ zIndex: '71' });

        // Close depth-1 clean slideout -> depth-0 regains active non-inert state
        const closeButtons = screen.getAllByRole('button', { name: 'Close slideout' });
        fireEvent.click(closeButtons[closeButtons.length - 1]);
        await waitFor(() => {
            expect(screen.getAllByRole('dialog')).toHaveLength(1);
        });
        expect(screen.getByRole('dialog')).not.toHaveAttribute('inert');
        expect(screen.getByLabelText(/Name/i)).toHaveValue('Unsaved name');

        // Edit Author name in depth-0 slideout -> makes layer dirty
        const nameInput = screen.getByLabelText(/Name/i);
        fireEvent.change(nameInput, { target: { value: 'Elena Vance-Kerr' } });

        // Attempting to close dirty slideout opens Discard unsaved changes? AlertDialog, and keeping
        // the edits returns focus to where it was
        nameInput.focus();
        fireEvent.click(screen.getByRole('button', { name: 'Close slideout' }));
        expect(await screen.findByText('Discard unsaved changes?')).toBeInTheDocument();
        fireEvent.click(screen.getByRole('button', { name: 'Keep Editing' }));
        await waitFor(() => {
            expect(screen.queryByText('Discard unsaved changes?')).not.toBeInTheDocument();
        });
        await waitFor(() => expect(nameInput).toHaveFocus());

        // Pressing Cmd+S (`dispatchSaveShortcut`) must save SlideoutDrawer (priority 10) NOT parent EntriesEdit (priority 0)!
        dispatchSaveShortcut();

        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledWith(
                '/cp/collections/authors/entries/author-1',
                expect.objectContaining({
                    method: 'PUT',
                    credentials: 'same-origin',
                    headers: expect.objectContaining({
                        'X-XSRF-TOKEN': 'test-xsrf-token-123',
                    }),
                }),
            );
        });

        // Parent EntriesEdit PUT must NOT have been triggered, and parent ElementCard must update to "Elena Vance-Kerr"!
        expect(mockPut).not.toHaveBeenCalled();
        expect(await screen.findByText('Elena Vance-Kerr')).toBeInTheDocument();
        expect(screen.getByText('Principal Editor')).toBeInTheDocument();
    });

    it('enforces MAX_SLIDEOUT_DEPTH = 3 and triggers warning toast with full-editor action on 4th push', () => {
        const parentSave = vi.fn();

        function DepthHarness() {
            const { openCustomSlideout, layers } = useSlideoutStack();
            useSaveScope({
                scopeId: 'parent',
                priority: 0,
                isDirty: true,
                onSave: parentSave,
            });

            return (
                <div>
                    <span data-testid="layer-count">{layers.length}</span>
                    <button
                        type="button"
                        onClick={() =>
                            openCustomSlideout({
                                title: `Layer ${layers.length + 1}`,
                                editUrl: '/cp/collections/articles/entries/deep',
                                renderContent: () => <div>Custom body</div>,
                            })
                        }
                    >
                        Push Layer
                    </button>
                </div>
            );
        }

        render(
            <SlideoutStackProvider>
                <DepthHarness />
                <SlideoutStackHost rootLabel="Articles" />
            </SlideoutStackProvider>,
        );

        const pushBtn = screen.getByRole('button', { name: 'Push Layer' });
        fireEvent.click(pushBtn);
        fireEvent.click(pushBtn);
        fireEvent.click(pushBtn);
        expect(screen.getByTestId('layer-count')).toHaveTextContent('3');

        // 4th push is blocked and shows warning toast
        fireEvent.click(pushBtn);
        expect(screen.getByTestId('layer-count')).toHaveTextContent('3');
        expect(mockToastWarning).toHaveBeenCalledWith(
            'Maximum slideout nesting reached (3 levels).',
            expect.objectContaining({
                action: expect.objectContaining({ label: 'Open in full editor' }),
            }),
        );
    });
});
