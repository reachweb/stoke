import * as React from 'react';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { TooltipProvider } from '@/components/ui/tooltip';
import { resetSaveScopeRegistryForTest } from '@/hooks/useHotkeys';
import type {
    EditorialReviewSummary,
    EntryEditorPayload,
    EntryLocale,
    ProvisionalAutosave,
} from '@/types/blueprint';
import type { SharedPageProps, SharedSite } from '@/types/inertia';

// ---------------------------------------------------------------------------
// Inertia, Sonner & fetch mocks
// ---------------------------------------------------------------------------

const mocks = vi.hoisted(() => ({
    visit: vi.fn(),
    post: vi.fn(),
    put: vi.fn(),
    delete: vi.fn(),
    reload: vi.fn(),
    toast: vi.fn(),
    toastSuccess: vi.fn(),
    toastError: vi.fn(),
    toastWarning: vi.fn(),
}));

type BeforeListener = (event: {
    preventDefault: () => void;
    detail: {
        visit: {
            url: URL;
            method: string;
            data?: Record<string, unknown>;
            preserveScroll?: boolean;
            preserveState?: boolean;
            prefetch?: boolean;
        };
    };
}) => void;
const beforeListeners = new Set<BeforeListener>();

const SITE_EN: SharedSite = {
    handle: 'default',
    name: 'Fieldnotes Journal',
    locale: 'en',
    urlPrefix: '/',
    domain: 'fieldnotes.dev',
    monogram: 'FJ',
    isDefault: true,
};
const SITE_FR: SharedSite = {
    handle: 'fr',
    name: 'Fieldnotes FR',
    locale: 'fr',
    urlPrefix: '/fr',
    domain: 'fieldnotes.dev',
    monogram: 'FR',
    isDefault: false,
};
const SITE_DE: SharedSite = {
    handle: 'de',
    name: 'Fieldnotes DE',
    locale: 'de',
    urlPrefix: '/de',
    domain: 'fieldnotes.dev',
    monogram: 'DE',
    isDefault: false,
};

function baseSharedProps(): SharedPageProps {
    return {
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
            taxonomies: [],
            globals: [],
            navigationsCount: 0,
            assetsCount: 0,
            git: { enabled: false, branch: 'main', ahead: 0, syncedLabel: 'synced' },
        },
        sites: [SITE_EN],
        activeSite: SITE_EN,
        flash: {},
        aiPendingCount: 0,
        errors: {},
    };
}

let pageProps: SharedPageProps = baseSharedProps();

vi.mock('sonner', () => ({
    toast: Object.assign((...args: unknown[]) => mocks.toast(...args), {
        success: (...args: unknown[]) => mocks.toastSuccess(...args),
        error: (...args: unknown[]) => mocks.toastError(...args),
        warning: (...args: unknown[]) => mocks.toastWarning(...args),
        info: vi.fn(),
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
        <a
            href={href}
            data-preserve-scroll={preserveScroll ? 'true' : undefined}
            {...rest}
        >
            {children}
        </a>
    ),
    usePage: () => ({ props: pageProps, flash: {} }),
    router: {
        visit: (...args: unknown[]) => mocks.visit(...args),
        post: (...args: unknown[]) => mocks.post(...args),
        put: (...args: unknown[]) => mocks.put(...args),
        delete: (...args: unknown[]) => mocks.delete(...args),
        reload: (...args: unknown[]) => mocks.reload(...args),
        on: (event: string, listener: BeforeListener) => {
            if (event === 'before') {
                beforeListeners.add(listener);
                return () => beforeListeners.delete(listener);
            }
            return () => {};
        },
    },
}));

import EntriesEdit from '@/pages/Entries/Edit';

type FetchHandler = (url: string, init: RequestInit) => Response | Promise<Response>;

function jsonResponse(status: number, body: unknown): Response {
    return new Response(status === 204 ? null : JSON.stringify(body), {
        status,
        headers: { 'Content-Type': 'application/json' },
    });
}

let fetchHandler: FetchHandler = () => jsonResponse(404, {});
const fetchMock = vi.fn((input: RequestInfo | URL, init: RequestInit = {}) =>
    Promise.resolve(fetchHandler(String(input), init)),
);

function fetchCallsTo(fragment: string): Array<{ url: string; init: RequestInit; body: unknown }> {
    return fetchMock.mock.calls
        .filter(([input]) => String(input).includes(fragment))
        .map(([input, init]) => {
            const req = (init ?? {}) as RequestInit;
            return {
                url: String(input),
                init: req,
                body: typeof req.body === 'string' ? JSON.parse(req.body) : undefined,
            };
        });
}

function headerOf(init: RequestInit, name: string): string | null {
    return new Headers(init.headers).get(name);
}

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

type VisitOptions = {
    headers?: Record<string, string>;
    onSuccess?: () => void;
    onError?: (errors: Record<string, string>) => void;
    onHttpException?: (res: { status: number; data: unknown }) => boolean | undefined;
    onFinish?: () => void;
};

const LATEST_ON_DISK = {
    id: 'art-1',
    slug: 'zero-js-sites',
    status: 'published',
    publishedAt: '2026-12-01',
    updatedAt: '2026-12-21T09:00:00Z',
    updatedRelative: '12 seconds ago',
    updatedBy: 'Elena Vance',
    etag: 'etag-disk',
    data: { title: 'Title saved by Elena', body: 'Body saved by Elena', meta_title: '' },
    bodyMarkdown: '',
};

function buildPayload(overrides: Partial<EntryEditorPayload> = {}): EntryEditorPayload {
    const base: EntryEditorPayload = {
        mode: 'edit',
        collection: {
            handle: 'articles',
            title: 'Articles',
            singularTitle: 'Article',
            route: '/blog/{slug}',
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
                        { handle: 'body', display: 'Body', type: 'markdown' },
                    ],
                },
                {
                    key: 'seo',
                    display: 'SEO',
                    placement: 'main',
                    fields: [{ handle: 'meta_title', display: 'Meta title', type: 'text' }],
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
                meta_title: { type: ['string', 'null'] },
            },
        },
        entry: {
            id: 'art-1',
            collection: 'articles',
            blueprint: 'article',
            site: 'default',
            slug: 'zero-js-sites',
            uri: '/blog/zero-js-sites',
            status: 'draft',
            publishedAt: null,
            updatedLabel: '2m ago',
            sourcePath: 'content/articles/zero-js-sites.md',
            etag: 'etag-1',
            data: { title: 'Deploying Zero-JS Sites', body: 'Markdown in Git.', meta_title: '' },
            bodyMarkdown: '',
            backlinks: [],
        },
        locales: [],
        hydratedRelations: { entries: {}, terms: {}, assets: {} },
        colorPresets: [],
        submitUrl: '/cp/collections/articles/entries/art-1',
        deleteUrl: '/cp/collections/articles/entries/art-1',
        revisionCount: 3,
    };
    return { ...base, ...overrides };
}

function buildCreatePayload(): EntryEditorPayload {
    const base = buildPayload();
    return {
        ...base,
        mode: 'create',
        entry: {
            ...base.entry,
            id: null,
            slug: '',
            uri: null,
            etag: null,
            data: {},
            sourcePath: 'content/articles/new.md',
        },
        submitUrl: '/cp/collections/articles/entries',
        deleteUrl: null,
        revisionCount: 0,
    };
}

function withPermissions(
    payload: EntryEditorPayload,
    permissions: Partial<EntryEditorPayload['collection']['permissions']>,
): EntryEditorPayload {
    return {
        ...payload,
        collection: {
            ...payload.collection,
            permissions: { ...payload.collection.permissions, ...permissions },
        },
    };
}

function renderEditor(payload: EntryEditorPayload = buildPayload()) {
    const utils = render(
        <TooltipProvider>
            <EntriesEdit {...payload} />
        </TooltipProvider>,
    );
    return {
        ...utils,
        rerenderEditor: (next: EntryEditorPayload) =>
            utils.rerender(
                <TooltipProvider>
                    <EntriesEdit {...next} />
                </TooltipProvider>,
            ),
    };
}

function titleInput(): HTMLTextAreaElement {
    return screen.getByLabelText('Title') as HTMLTextAreaElement;
}

function editTitle(value: string) {
    fireEvent.change(titleInput(), { target: { value } });
}

function submitForm() {
    const form = document.querySelector('form[novalidate]');
    expect(form).not.toBeNull();
    fireEvent.submit(form!);
}

/** The desktop split "Publish"/"Save Draft" button next to the publishing options chevron. */
function publishSplitButton(): HTMLElement {
    const trigger = screen.getByTestId('publish-popover-trigger');
    return within(trigger.parentElement as HTMLElement).getAllByRole('button')[0];
}

function navigateAway(
    url: string,
    prefetch = false,
    extra: {
        method?: string;
        data?: Record<string, unknown>;
        preserveScroll?: boolean;
        preserveState?: boolean;
    } = {},
): ReturnType<typeof vi.fn> {
    const preventDefault = vi.fn();
    act(() => {
        for (const listener of beforeListeners) {
            listener({
                preventDefault,
                detail: {
                    visit: {
                        url: new URL(url),
                        method: extra.method ?? 'get',
                        data: extra.data,
                        preserveScroll: extra.preserveScroll,
                        preserveState: extra.preserveState,
                        prefetch,
                    },
                },
            });
        }
    });
    return preventDefault;
}

function mockPutResolution(resolve: (options: VisitOptions, data: Record<string, unknown>) => void) {
    mocks.put.mockImplementation(
        (_url: string, data: Record<string, unknown>, options: VisitOptions) => {
            resolve(options, data);
        },
    );
}

function conflictResponseBody() {
    return {
        error: 'etag_mismatch',
        expected: 'etag-1',
        actual: 'etag-disk',
        message: 'Conflict detected.',
        latest: LATEST_ON_DISK,
    };
}

const originalFetch = globalThis.fetch;

beforeEach(() => {
    pageProps = baseSharedProps();
    window.localStorage.clear();
    beforeListeners.clear();
    resetSaveScopeRegistryForTest();
    for (const fn of Object.values(mocks)) fn.mockReset();
    fetchMock.mockClear();
    fetchHandler = () => jsonResponse(404, {});
    globalThis.fetch = fetchMock as unknown as typeof fetch;
    document.cookie = 'XSRF-TOKEN=test-xsrf-token';
});

afterEach(() => {
    globalThis.fetch = originalFetch;
    vi.restoreAllMocks();
});

// ---------------------------------------------------------------------------
// 1. Create vs edit mode & saving through Inertia
// ---------------------------------------------------------------------------

describe('Entries/Edit — create mode', () => {
    it('blocks saving an empty new entry with a client validation toast and never posts', async () => {
        renderEditor(buildCreatePayload());

        expect(document.title).toBe('New Article · Articles');
        // History is unavailable and there is no delete action before the entry exists.
        expect(screen.getByRole('button', { name: /History/ })).toBeDisabled();
        expect(screen.queryByRole('button', { name: /Delete article/i })).not.toBeInTheDocument();
        expect(screen.queryByTestId('entry-autosave-banner')).not.toBeInTheDocument();

        submitForm();

        await waitFor(() => expect(mocks.toastError).toHaveBeenCalled());
        const [message, options] = mocks.toastError.mock.calls[0];
        expect(message).toMatch(/needs? attention/);
        expect(options).toMatchObject({ id: 'entry-validation-summary' });
        expect(options.action.label).toBe('Jump to first ↵');
        expect(mocks.post).not.toHaveBeenCalled();
        expect(mocks.put).not.toHaveBeenCalled();
    });

    it('auto-syncs the slug from the title and POSTs published status from the Publish button', async () => {
        renderEditor(buildCreatePayload());

        editTitle('My First Field Report');
        const slugInput = document.getElementById('entry-slug') as HTMLInputElement;
        expect(slugInput.value).toBe('my-first-field-report');
        expect(document.title).toBe('My First Field Report · Articles');

        fireEvent.click(publishSplitButton());

        await waitFor(() => expect(mocks.post).toHaveBeenCalledTimes(1));
        const [url, body, options] = mocks.post.mock.calls[0];
        expect(url).toBe('/cp/collections/articles/entries');
        expect(body).toMatchObject({
            slug: 'my-first-field-report',
            status: 'published',
            blueprint: 'article',
            site: 'default',
            data: { title: 'My First Field Report' },
        });
        // No optimistic-concurrency header for a brand new entry.
        expect(options.headers).toBeUndefined();
        expect(fetchCallsTo('/publish')).toHaveLength(0);
    });

    it('preserves scheduled publishAt when scheduling a new entry', async () => {
        renderEditor(buildCreatePayload());

        editTitle('Scheduled Launch');
        fireEvent.click(screen.getByTestId('publish-popover-trigger'));
        fireEvent.click(await screen.findByTestId('publish-option-schedule'));
        fireEvent.change(screen.getByLabelText('Schedule date (UTC)'), {
            target: { value: '2030-12-24' },
        });
        fireEvent.change(screen.getByLabelText('Schedule time (UTC)'), {
            target: { value: '09:00' },
        });
        fireEvent.click(screen.getByTestId('publish-popover-confirm'));

        await waitFor(() => expect(mocks.post).toHaveBeenCalledTimes(1));
        expect(mocks.post.mock.calls[0][1]).toMatchObject({
            slug: 'scheduled-launch',
            status: 'scheduled',
            publishedAt: '2030-12-24T09:00:00.000Z',
            data: { title: 'Scheduled Launch' },
        });
        expect(fetchCallsTo('/schedule')).toHaveLength(0);
    });

    it('preserves reviewer and note when submitting a new entry for review', async () => {
        renderEditor({
            ...buildCreatePayload(),
            reviewers: [
                {
                    id: 10,
                    name: 'Elena Vance',
                    email: 'elena@fieldnotes.dev',
                    initials: 'EV',
                    role: 'Editor',
                },
            ],
        });

        editTitle('Review Draft');
        fireEvent.click(screen.getByTestId('publish-popover-trigger'));
        fireEvent.click(await screen.findByTestId('publish-option-review'));
        fireEvent.click(screen.getByRole('button', { name: /Add a note/i }));
        fireEvent.change(screen.getByPlaceholderText(/one-line note/i), {
            target: { value: '  Please check the intro.  ' },
        });
        fireEvent.click(screen.getByTestId('publish-popover-confirm'));

        await waitFor(() => expect(mocks.post).toHaveBeenCalledTimes(1));
        expect(mocks.post.mock.calls[0][1]).toMatchObject({
            slug: 'review-draft',
            status: 'in_review',
            reviewerId: 10,
            note: 'Please check the intro.',
            data: { title: 'Review Draft' },
        });
        expect(fetchCallsTo('/submit-review')).toHaveLength(0);
    });

    it('toasts a workflow-only server error when submitting a new entry for review fails', async () => {
        mocks.post.mockImplementationOnce(
            (_url: string, _data: unknown, options: VisitOptions) => {
                options.onError?.({ reviewerId: 'Selected reviewer was not found.' });
                options.onFinish?.();
            },
        );
        renderEditor(buildCreatePayload());

        editTitle('Bad Reviewer Draft');
        fireEvent.click(screen.getByTestId('publish-popover-trigger'));
        fireEvent.click(await screen.findByTestId('publish-option-review'));
        fireEvent.click(screen.getByTestId('publish-popover-confirm'));

        await waitFor(() =>
            expect(mocks.toastError).toHaveBeenCalledWith('Selected reviewer was not found.'),
        );
    });
});

describe('Entries/Edit — saving an existing entry', () => {
    it('PUTs with If-Match, clears the dirty state, and bumps the revision count on success', async () => {
        mockPutResolution((options) => {
            options.onSuccess?.();
            options.onFinish?.();
        });
        renderEditor();

        const historyButton = screen.getByRole('button', { name: /History/ });
        expect(historyButton).toHaveTextContent('3');

        editTitle('Deploying Zero-JS Sites, Revised');
        expect(screen.getByText('1 unsaved change')).toBeInTheDocument();

        submitForm();

        await waitFor(() => expect(mocks.put).toHaveBeenCalledTimes(1));
        const [url, body, options] = mocks.put.mock.calls[0];
        expect(url).toBe('/cp/collections/articles/entries/art-1');
        expect(options.headers).toEqual({ 'If-Match': '"etag-1"' });
        expect(body).toMatchObject({
            slug: 'zero-js-sites',
            status: 'draft',
            expectedEtag: 'etag-1',
            data: { title: 'Deploying Zero-JS Sites, Revised' },
        });

        await waitFor(() => expect(screen.queryByText('1 unsaved change')).not.toBeInTheDocument());
        expect(historyButton).toHaveTextContent('4');
        expect(titleInput().value).toBe('Deploying Zero-JS Sites, Revised');
    });

    it('surfaces server validation errors inline and jumps to the section that holds the field', async () => {
        mockPutResolution((options) => {
            options.onError?.({ 'data.meta_title': 'Meta title is already used by another entry.' });
            options.onFinish?.();
        });
        renderEditor();

        editTitle('Changed title');
        submitForm();

        // The SEO tab is activated so the failing field is visible.
        expect(await screen.findByText('Search & sharing')).toBeInTheDocument();
        expect(
            screen.getByText('Meta title is already used by another entry.'),
        ).toBeInTheDocument();
        expect(mocks.toastError).toHaveBeenCalledWith(
            '1 field needs attention',
            expect.objectContaining({ id: 'entry-validation-summary' }),
        );
        // Still dirty: a failed save must not discard the user's edits.
        fireEvent.click(screen.getByRole('tab', { name: /Content/ }));
        expect(titleInput().value).toBe('Changed title');
    });

    it('re-opens a hidden inspector when the server rejects the slug', async () => {
        mockPutResolution((options) => {
            options.onError?.({ 'meta.slug': 'That slug is taken.' });
            options.onFinish?.();
        });
        renderEditor();

        fireEvent.keyDown(window, { key: '\\', metaKey: true });
        expect(screen.queryByTestId('entry-meta-inspector')).not.toBeInTheDocument();
        expect(window.localStorage.getItem('stoke-inspector-open')).toBe('false');

        editTitle('Changed title');
        submitForm();

        const inspector = await screen.findByTestId('entry-meta-inspector');
        expect(within(inspector).getByText('That slug is taken.')).toBeInTheDocument();
    });

    it('saves with Cmd+S when dirty and reports "All changes saved" when clean', async () => {
        renderEditor();

        fireEvent.keyDown(window, { key: 's', metaKey: true });
        expect(mocks.toast).toHaveBeenCalledWith('All changes saved');
        expect(mocks.put).not.toHaveBeenCalled();

        editTitle('Edited via keyboard');
        fireEvent.keyDown(window, { key: 's', metaKey: true });
        await waitFor(() => expect(mocks.put).toHaveBeenCalledTimes(1));
        expect(mocks.put.mock.calls[0][1]).toMatchObject({
            data: { title: 'Edited via keyboard' },
        });
    });

    it('Discard restores the values that were loaded from disk', () => {
        renderEditor();

        editTitle('Throwaway edit');
        fireEvent.click(screen.getByRole('button', { name: 'Discard' }));

        expect(titleInput().value).toBe('Deploying Zero-JS Sites');
        expect(screen.queryByText(/unsaved change/)).not.toBeInTheDocument();
        expect(mocks.toast).toHaveBeenCalledWith('Unsaved changes discarded.');
    });

    it('resets the form when the server sends a new version of the entry', () => {
        const payload = buildPayload();
        const { rerenderEditor } = renderEditor(payload);

        editTitle('Local edit that is now stale');

        rerenderEditor({
            ...payload,
            entry: {
                ...payload.entry,
                etag: 'etag-2',
                data: { ...payload.entry.data, title: 'Title from the server' },
            },
            revisionCount: 9,
        });

        expect(titleInput().value).toBe('Title from the server');
        expect(screen.queryByText(/unsaved change/)).not.toBeInTheDocument();
        expect(screen.getByRole('button', { name: /History/ })).toHaveTextContent('9');
    });
});

// ---------------------------------------------------------------------------
// 2. Permission-gated UI
// ---------------------------------------------------------------------------

describe('Entries/Edit — permissions', () => {
    it('renders a read-only editor without save, publish or delete controls when the user cannot edit', () => {
        renderEditor(withPermissions(buildPayload(), { canEdit: false, canDelete: false }));

        expect(titleInput()).toBeDisabled();
        expect(document.getElementById('entry-slug')).toBeDisabled();
        expect(screen.getByLabelText('Entry status')).toBeDisabled();
        expect(screen.queryByTestId('publish-popover-trigger')).not.toBeInTheDocument();
        expect(screen.queryByRole('button', { name: 'Publish' })).not.toBeInTheDocument();
        expect(screen.queryByRole('button', { name: /Delete article/i })).not.toBeInTheDocument();
    });

    it('offers "Save Draft" instead of Publish and locks the status of a live entry for non-publishers', () => {
        const payload = withPermissions(buildPayload(), { canPublish: false });
        renderEditor({ ...payload, entry: { ...payload.entry, status: 'published' } });

        expect(publishSplitButton()).toHaveTextContent('Save Draft');
        expect(screen.getByLabelText('Entry status')).toBeDisabled();
    });

    it('saves a non-publisher\'s edits to a live entry as a draft from the mobile primary action', async () => {
        const payload = withPermissions(buildPayload(), { canPublish: false });
        renderEditor({ ...payload, entry: { ...payload.entry, status: 'published' } });

        editTitle('Edit by a contributor');
        // The mobile top bar renders first; its primary action saves through the regular PUT.
        const [mobileSave] = screen.getAllByRole('button', { name: 'Save Draft' });
        expect(mobileSave).not.toBe(publishSplitButton());
        fireEvent.click(mobileSave);

        await waitFor(() => expect(mocks.put).toHaveBeenCalledTimes(1));
        expect(mocks.put.mock.calls[0][1]).toMatchObject({ status: 'draft' });
    });
});

// ---------------------------------------------------------------------------
// 3. Delete flow
// ---------------------------------------------------------------------------

describe('Entries/Edit — delete', () => {
    it('warns about backlinks, force-deletes, and reports a failed delete', async () => {
        mocks.delete.mockImplementation(
            (_url: string, options: { onError?: () => void; onFinish?: () => void }) => {
                options.onError?.();
                options.onFinish?.();
            },
        );
        const payload = buildPayload();
        renderEditor({
            ...payload,
            entry: {
                ...payload.entry,
                backlinks: [
                    { id: 'a', title: 'Linked A' },
                    { id: 'b', title: 'Linked B' },
                ] as unknown as EntryEditorPayload['entry']['backlinks'],
            },
        });

        fireEvent.click(screen.getByRole('button', { name: /Delete article/i }));
        const dialog = await screen.findByRole('alertdialog');
        expect(within(dialog).getByText(/Delete .Deploying Zero-JS Sites.\?/)).toBeInTheDocument();
        expect(within(dialog).getByText(/2 other entries link to this entry/)).toBeInTheDocument();

        fireEvent.click(within(dialog).getByRole('button', { name: 'Delete entry' }));

        expect(mocks.delete).toHaveBeenCalledWith(
            '/cp/collections/articles/entries/art-1',
            expect.objectContaining({ data: { force: true } }),
        );
        expect(mocks.toastError).toHaveBeenCalledWith('Unable to delete this entry.');
        await waitFor(() => expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument());
    });

    it('deletes an entry without backlinks without forcing', async () => {
        renderEditor();
        fireEvent.click(screen.getByRole('button', { name: /Delete article/i }));
        const dialog = await screen.findByRole('alertdialog');
        expect(within(dialog).queryByText(/link to this entry/)).not.toBeInTheDocument();
        fireEvent.click(within(dialog).getByRole('button', { name: 'Delete entry' }));
        expect(mocks.delete).toHaveBeenCalledWith(
            '/cp/collections/articles/entries/art-1',
            expect.objectContaining({ data: undefined }),
        );
    });
});

// ---------------------------------------------------------------------------
// 4. Publishing workflow endpoints
// ---------------------------------------------------------------------------

describe('Entries/Edit — publishing workflow', () => {
    it('publishes through the workflow endpoint, applies the new status and etag, and reloads props', async () => {
        fetchHandler = (url) =>
            url.endsWith('/publish')
                ? jsonResponse(200, {
                      status: 'published',
                      publishedAt: '2026-12-21',
                      etag: 'etag-2',
                      message: 'Published to fieldnotes.dev.',
                  })
                : jsonResponse(404, {});
        mockPutResolution((options) => {
            options.onSuccess?.();
            options.onFinish?.();
        });
        renderEditor();

        editTitle('Ready to go live');
        fireEvent.click(publishSplitButton());

        await waitFor(() =>
            expect(mocks.toastSuccess).toHaveBeenCalledWith('Published to fieldnotes.dev.'),
        );
        const [call] = fetchCallsTo('/publish');
        expect(call.url).toBe('/cp/collections/articles/entries/art-1/publish');
        expect(call.init.method).toBe('POST');
        expect(headerOf(call.init, 'If-Match')).toBe('"etag-1"');
        expect(call.body).toMatchObject({
            slug: 'zero-js-sites',
            expectedEtag: 'etag-1',
            data: { title: 'Ready to go live' },
        });

        expect(screen.getByLabelText('Entry status')).toHaveTextContent('Published');
        expect(screen.queryByText(/unsaved change/)).not.toBeInTheDocument();
        expect(mocks.reload).toHaveBeenCalledWith(
            expect.objectContaining({ only: expect.arrayContaining(['entry', 'reviewers']) }),
        );

        // The next save carries the etag returned by the workflow endpoint.
        editTitle('Post-publish tweak');
        submitForm();
        await waitFor(() => expect(mocks.put).toHaveBeenCalledTimes(1));
        expect(mocks.put.mock.calls[0][2].headers).toEqual({ 'If-Match': '"etag-2"' });
    });

    it.each([
        {
            name: '422 with field errors',
            status: 422,
            body: { errors: { 'data.title': 'Title must be unique.' } },
            expectError: ['1 field needs attention', expect.any(Object)],
            inline: 'Title must be unique.',
        },
        {
            name: '422 without field errors',
            status: 422,
            body: { message: 'Blueprint requires an excerpt to publish.' },
            expectError: ['Blueprint requires an excerpt to publish.'],
        },
        {
            name: '422 with neither errors nor message',
            status: 422,
            body: {},
            expectError: ['Please fix the highlighted fields before continuing.'],
        },
        {
            name: '409 that is not an etag mismatch',
            status: 409,
            body: { message: 'A publish workflow is already running.' },
            expectError: ['A publish workflow is already running.'],
        },
        {
            name: '409 without a message',
            status: 409,
            body: { error: 'locked' },
            expectError: ['Entry could not be updated due to a conflict.'],
        },
        {
            name: '500 without a message',
            status: 500,
            body: {},
            expectError: ['Unable to complete action (HTTP 500).'],
        },
        {
            name: '403 with a message',
            status: 403,
            body: { message: 'You may not publish this entry.' },
            expectError: ['You may not publish this entry.'],
        },
    ])('reports a $name response without changing the entry status', async ({ status, body, expectError, inline }) => {
        fetchHandler = (url) => (url.endsWith('/publish') ? jsonResponse(status, body) : jsonResponse(404, {}));
        renderEditor();

        fireEvent.click(publishSplitButton());

        await waitFor(() => expect(mocks.toastError).toHaveBeenCalledWith(...expectError));
        if (inline) {
            expect(screen.getByText(inline)).toBeInTheDocument();
        }
        expect(screen.getByLabelText('Entry status')).toHaveTextContent('Draft');
        expect(mocks.reload).not.toHaveBeenCalled();
        expect(mocks.toastSuccess).not.toHaveBeenCalled();
        // The publish controls are usable again after the failure.
        expect(publishSplitButton()).not.toBeDisabled();
    });

    it('reports a network failure while publishing', async () => {
        fetchHandler = () => {
            throw new TypeError('Failed to fetch');
        };
        renderEditor();

        fireEvent.click(publishSplitButton());

        await waitFor(() =>
            expect(mocks.toastError).toHaveBeenCalledWith(
                'Network error while updating publishing workflow.',
            ),
        );
        expect(publishSplitButton()).not.toBeDisabled();
    });

    it('opens the conflict modal when the publish endpoint reports an etag mismatch', async () => {
        fetchHandler = (url) =>
            url.endsWith('/publish') ? jsonResponse(409, conflictResponseBody()) : jsonResponse(404, {});
        renderEditor();

        fireEvent.click(publishSplitButton());

        expect(await screen.findByTestId('conflict-409-modal')).toBeInTheDocument();
        expect(mocks.toastError).not.toHaveBeenCalled();
    });

    it('schedules, submits for review, and reverts to draft through their own endpoints', async () => {
        fetchHandler = (url) => {
            if (url.endsWith('/schedule')) return jsonResponse(200, { status: 'scheduled' });
            if (url.endsWith('/submit-review')) return jsonResponse(200, { status: 'in_review' });
            if (url.endsWith('/draft')) return jsonResponse(200, { status: 'draft', publishedAt: null });
            return jsonResponse(404, {});
        };
        renderEditor({
            ...buildPayload(),
            reviewers: [
                { id: 10, name: 'Elena Vance', email: 'elena@fieldnotes.dev', initials: 'EV', role: 'Editor' },
            ],
        });

        // Schedule
        fireEvent.click(screen.getByTestId('publish-popover-trigger'));
        fireEvent.click(await screen.findByTestId('publish-option-schedule'));
        fireEvent.change(screen.getByLabelText('Schedule date (UTC)'), {
            target: { value: '2030-12-24' },
        });
        fireEvent.change(screen.getByLabelText('Schedule time (UTC)'), {
            target: { value: '09:00' },
        });
        fireEvent.click(screen.getByTestId('publish-popover-confirm'));
        await waitFor(() => expect(fetchCallsTo('/schedule')).toHaveLength(1));
        expect(fetchCallsTo('/schedule')[0].body).toMatchObject({
            publishAt: '2030-12-24T09:00:00.000Z',
        });
        await waitFor(() =>
            expect(screen.getByLabelText('Entry status')).toHaveTextContent('Scheduled'),
        );

        // Submit for review with a note that gets trimmed
        fireEvent.click(screen.getByTestId('publish-popover-trigger'));
        fireEvent.click(await screen.findByTestId('publish-option-review'));
        fireEvent.click(screen.getByRole('button', { name: /Add a note/i }));
        fireEvent.change(screen.getByPlaceholderText(/one-line note/i), {
            target: { value: '  Please check the intro.  ' },
        });
        fireEvent.click(screen.getByTestId('publish-popover-confirm'));
        await waitFor(() => expect(fetchCallsTo('/submit-review')).toHaveLength(1));
        expect(fetchCallsTo('/submit-review')[0].body).toMatchObject({
            reviewerId: 10,
            note: 'Please check the intro.',
        });
        await waitFor(() =>
            expect(screen.getByLabelText('Entry status')).toHaveTextContent('In Review'),
        );

        // Revert to draft
        fireEvent.click(screen.getByTestId('publish-popover-trigger'));
        fireEvent.click(await screen.findByTestId('publish-option-draft'));
        fireEvent.click(screen.getByTestId('publish-popover-confirm'));
        await waitFor(() => expect(fetchCallsTo('/draft')).toHaveLength(1));
        await waitFor(() =>
            expect(screen.getByLabelText('Entry status')).toHaveTextContent('Draft'),
        );
        expect(mocks.reload).toHaveBeenCalledTimes(3);
    });
});

// ---------------------------------------------------------------------------
// 5. Editorial review decisions
// ---------------------------------------------------------------------------

const ACTIVE_REVIEW: EditorialReviewSummary = {
    id: 42,
    status: 'in_review',
    authorId: 2,
    authorName: 'Samira Malik',
    authorInitials: 'SM',
    reviewerId: 1,
    reviewerName: 'Theo Brennan',
    note: 'Tightened the intro.',
    createdAt: '2026-12-21T08:00:00Z',
    createdRelative: '1 hour ago',
    isCurrentUserReviewer: true,
    canDecide: true,
};

function reviewPayload(): EntryEditorPayload {
    const payload = buildPayload();
    return {
        ...payload,
        entry: { ...payload.entry, status: 'in_review' },
        activeReview: ACTIVE_REVIEW,
    };
}

describe('Entries/Edit — reviewer decisions', () => {
    it('shows the reviewer action bar instead of the publish popover and approves the entry', async () => {
        fetchHandler = (url) =>
            url.endsWith('/reviews/42/decide')
                ? jsonResponse(200, { entryStatus: 'published', etag: 'etag-approved' })
                : jsonResponse(404, {});
        renderEditor(reviewPayload());

        expect(screen.queryByTestId('publish-popover-trigger')).not.toBeInTheDocument();
        expect(screen.getByTestId('inspector-review-card')).toBeInTheDocument();
        // In-review entries lock the slug with a review-specific hint.
        expect(screen.getByText('Locked after review')).toBeInTheDocument();

        fireEvent.click(screen.getByTestId('reviewer-approve-publish'));

        await waitFor(() =>
            expect(mocks.toastSuccess).toHaveBeenCalledWith('Entry approved and published.'),
        );
        const [call] = fetchCallsTo('/reviews/42/decide');
        expect(call.init.method).toBe('POST');
        expect(call.body).toEqual({ decision: 'approve' });
        expect(screen.getByLabelText('Entry status')).toHaveTextContent('Published');
        expect(mocks.reload).toHaveBeenCalledTimes(1);
    });

    it('sends trimmed feedback when requesting changes and reports a rejected decision', async () => {
        fetchHandler = (url) =>
            url.endsWith('/reviews/42/decide')
                ? jsonResponse(409, { message: 'This review was already decided.' })
                : jsonResponse(404, {});
        renderEditor(reviewPayload());

        fireEvent.click(screen.getByTestId('reviewer-request-changes-trigger'));
        fireEvent.change(await screen.findByLabelText(/Feedback for Samira/i), {
            target: { value: '  Please verify the benchmark numbers.  ' },
        });
        fireEvent.click(screen.getByTestId('reviewer-send-back-confirm'));

        await waitFor(() =>
            expect(mocks.toastError).toHaveBeenCalledWith('This review was already decided.'),
        );
        expect(fetchCallsTo('/reviews/42/decide')[0].body).toEqual({
            decision: 'request_changes',
            feedback: 'Please verify the benchmark numbers.',
        });
        expect(screen.getByLabelText('Entry status')).toHaveTextContent('In Review');
        expect(mocks.reload).not.toHaveBeenCalled();
    });

    it('falls back to the default request-changes message and reports network failures', async () => {
        let fail = false;
        fetchHandler = (url) => {
            if (!url.endsWith('/reviews/42/decide')) return jsonResponse(404, {});
            if (fail) throw new TypeError('offline');
            return jsonResponse(200, { status: 'draft' });
        };
        renderEditor(reviewPayload());

        fireEvent.click(screen.getByTestId('reviewer-request-changes-trigger'));
        fireEvent.change(await screen.findByLabelText(/Feedback for Samira/i), {
            target: { value: 'Needs a stronger ending.' },
        });
        fireEvent.click(screen.getByTestId('reviewer-send-back-confirm'));
        await waitFor(() =>
            expect(mocks.toastSuccess).toHaveBeenCalledWith(
                'Changes requested and sent back to Draft.',
            ),
        );
        expect(screen.getByLabelText('Entry status')).toHaveTextContent('Draft');

        fail = true;
        fireEvent.click(screen.getByTestId('reviewer-approve-publish'));
        await waitFor(() =>
            expect(mocks.toastError).toHaveBeenCalledWith(
                'Network error while recording review decision.',
            ),
        );
    });

    it('shows the reviewer feedback callout on a draft that was sent back', () => {
        renderEditor({
            ...buildPayload(),
            latestFeedbackReview: {
                ...ACTIVE_REVIEW,
                status: 'changes_requested',
                reviewerName: 'Elena Vance',
                feedback: 'Cut the second paragraph.',
            },
        });

        const callout = screen.getByTestId('inspector-review-feedback');
        expect(callout).toHaveTextContent('Changes requested by Elena Vance');
        expect(callout).toHaveTextContent('Cut the second paragraph.');
        // The publish popover is still available because there is no active review to decide.
        expect(screen.getByTestId('publish-popover-trigger')).toBeInTheDocument();
    });
});

// ---------------------------------------------------------------------------
// 6. 409 conflict resolution
// ---------------------------------------------------------------------------

describe('Entries/Edit — conflict resolution after a 409 save', () => {
    async function renderWithConflict() {
        mocks.put.mockImplementationOnce(
            (_url: string, _data: unknown, options: VisitOptions) => {
                options.onHttpException?.({ status: 409, data: conflictResponseBody() });
                options.onFinish?.();
            },
        );
        const utils = renderEditor();
        editTitle('My local title');
        submitForm();
        expect(await screen.findByTestId('conflict-409-modal')).toBeInTheDocument();
        return utils;
    }

    it('Reload Latest replaces local edits with the version on disk and adopts its etag', async () => {
        await renderWithConflict();

        fireEvent.click(screen.getByRole('button', { name: 'Reload Latest' }));

        await waitFor(() =>
            expect(screen.queryByTestId('conflict-409-modal')).not.toBeInTheDocument(),
        );
        expect(titleInput().value).toBe('Title saved by Elena');
        expect(screen.getByLabelText('Entry status')).toHaveTextContent('Published');
        expect(mocks.toast).toHaveBeenCalledWith('Reloaded latest version from disk.');
        expect(mocks.reload).toHaveBeenCalledWith(
            expect.objectContaining({ only: expect.arrayContaining(['entry', 'localization']) }),
        );

        // Subsequent saves send the etag that was just reloaded.
        editTitle('Edit on top of the latest version');
        submitForm();
        await waitFor(() => expect(mocks.put).toHaveBeenCalledTimes(2));
        expect(mocks.put.mock.calls[1][2].headers).toEqual({ 'If-Match': '"etag-disk"' });
    });

    it('Overwrite with My Version re-submits local values against the latest etag after confirmation', async () => {
        await renderWithConflict();
        mockPutResolution((options) => {
            options.onSuccess?.();
            options.onFinish?.();
        });

        fireEvent.click(screen.getByRole('button', { name: 'Overwrite with My Version' }));
        const confirm = await screen.findByTestId('conflict-overwrite-confirm');
        expect(mocks.put).toHaveBeenCalledTimes(1);
        fireEvent.click(within(confirm).getByRole('button', { name: 'Confirm Overwrite' }));

        await waitFor(() => expect(mocks.put).toHaveBeenCalledTimes(2));
        const [, body, options] = mocks.put.mock.calls[1];
        expect(options.headers).toEqual({ 'If-Match': '"etag-disk"' });
        expect(body).toMatchObject({
            expectedEtag: 'etag-disk',
            data: { title: 'My local title' },
        });
        await waitFor(() =>
            expect(screen.queryByTestId('conflict-409-modal')).not.toBeInTheDocument(),
        );
    });

    it('Reload & Review and View Field Diff open the field review drawer', async () => {
        await renderWithConflict();

        fireEvent.click(screen.getByRole('button', { name: /View Field Diff/ }));
        expect(await screen.findByTestId('conflict-field-review-drawer')).toBeInTheDocument();
        expect(screen.queryByTestId('conflict-409-modal')).not.toBeInTheDocument();

        fireEvent.click(screen.getByRole('button', { name: 'Close review changes' }));
        await waitFor(() =>
            expect(screen.queryByTestId('conflict-field-review-drawer')).not.toBeInTheDocument(),
        );
    });

    it('Reload & Review opens the drawer in resolve mode', async () => {
        await renderWithConflict();

        fireEvent.click(screen.getByRole('button', { name: /Reload & Review/ }));
        const drawer = await screen.findByTestId('conflict-field-review-drawer');
        expect(within(drawer).getByTestId('conflict-decision-progress')).toBeInTheDocument();
    });

    it('ignores a 409 that is not an etag mismatch', async () => {
        mocks.put.mockImplementationOnce(
            (_url: string, _data: unknown, options: VisitOptions) => {
                const handled = options.onHttpException?.({
                    status: 409,
                    data: { error: 'locked' },
                });
                expect(handled).toBeUndefined();
                options.onFinish?.();
            },
        );
        renderEditor();
        editTitle('Edit');
        submitForm();
        await waitFor(() => expect(mocks.put).toHaveBeenCalledTimes(1));
        expect(screen.queryByTestId('conflict-409-modal')).not.toBeInTheDocument();
    });
});

// ---------------------------------------------------------------------------
// 7. Unsaved-changes guards
// ---------------------------------------------------------------------------

describe('Entries/Edit — unsaved changes guard', () => {
    it('does not guard prefetches or clean editors, and blocks the browser unload when dirty', () => {
        renderEditor();

        expect(navigateAway('http://localhost/cp/collections/articles')).not.toHaveBeenCalled();

        const cleanUnload = new Event('beforeunload', { cancelable: true });
        window.dispatchEvent(cleanUnload);
        expect(cleanUnload.defaultPrevented).toBe(false);

        editTitle('Dirty now');
        expect(
            navigateAway('http://localhost/cp/collections/articles', true),
        ).not.toHaveBeenCalled();

        const dirtyUnload = new Event('beforeunload', { cancelable: true });
        window.dispatchEvent(dirtyUnload);
        expect(dirtyUnload.defaultPrevented).toBe(true);
    });

    it('"Save and leave" saves then continues to the blocked URL', async () => {
        mockPutResolution((options) => {
            options.onSuccess?.();
            options.onFinish?.();
        });
        renderEditor();
        editTitle('Edited before leaving');

        expect(navigateAway('http://localhost/cp/assets')).toHaveBeenCalledTimes(1);
        const dialog = await screen.findByRole('alertdialog');
        expect(within(dialog).getByText(/You changed 1 field in this entry/)).toBeInTheDocument();

        fireEvent.click(within(dialog).getByRole('button', { name: /Save and leave/ }));

        await waitFor(() => expect(mocks.visit).toHaveBeenCalledTimes(1));
        expect(mocks.put).toHaveBeenCalledTimes(1);
        expect(mocks.visit).toHaveBeenCalledWith('http://localhost/cp/assets', expect.any(Object));
        await waitFor(() => expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument());
    });

    it('"Save and leave" stays on the page when the save fails', async () => {
        mockPutResolution((options) => {
            options.onError?.({ 'data.title': 'Title is required.' });
            options.onFinish?.();
        });
        renderEditor();
        editTitle('Edited before leaving');

        navigateAway('http://localhost/cp/assets');
        const dialog = await screen.findByRole('alertdialog');
        fireEvent.click(within(dialog).getByRole('button', { name: /Save and leave/ }));

        await waitFor(() => expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument());
        expect(mocks.visit).not.toHaveBeenCalled();
        expect(screen.getByText('Title is required.')).toBeInTheDocument();
    });

    it('"Stay" closes the dialog without navigating', async () => {
        renderEditor();
        editTitle('Edited');
        navigateAway('http://localhost/cp/assets');
        const dialog = await screen.findByRole('alertdialog');
        fireEvent.click(within(dialog).getByRole('button', { name: 'Stay' }));
        await waitFor(() => expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument());
        expect(mocks.visit).not.toHaveBeenCalled();
        expect(titleInput().value).toBe('Edited');
    });
});

// ---------------------------------------------------------------------------
// 8. Provisional autosave
// ---------------------------------------------------------------------------

const AUTOSAVE: ProvisionalAutosave = {
    id: 7,
    entryId: 'art-1',
    baseEtag: 'etag-1',
    contentHash: 'hash',
    updatedAt: '2026-12-21T09:55:00Z',
    updatedRelative: '5 minutes ago',
    slug: 'zero-js-sites',
    status: 'draft',
    publishedAt: null,
    blueprint: 'article',
    data: { title: 'Autosaved title', body: 'Autosaved body', meta_title: '' },
    bodyMarkdown: '',
};

describe('Entries/Edit — provisional autosave', () => {
    it('writes a debounced autosave to SQL after edits and shows when it happened', async () => {
        fetchHandler = (url) =>
            url.endsWith('/entries/art-1/autosave')
                ? jsonResponse(200, { autosave: { ...AUTOSAVE, updatedRelative: 'just now' } })
                : jsonResponse(404, {});
        const setTimeoutSpy = vi.spyOn(window, 'setTimeout');
        renderEditor();

        editTitle('Edited and left idle');
        const autosaveTimer = setTimeoutSpy.mock.calls.filter(([, delay]) => delay === 30_000).at(-1);
        expect(autosaveTimer).toBeDefined();
        expect(fetchCallsTo('/autosave')).toHaveLength(0);

        await act(async () => {
            (autosaveTimer![0] as () => void)();
        });

        await waitFor(() =>
            expect(screen.getByText(/1 unsaved change · Auto-saved just now/)).toBeInTheDocument(),
        );
        const [call] = fetchCallsTo('/autosave');
        expect(call.url).toBe('/cp/entries/art-1/autosave');
        expect(call.init.method).toBe('PUT');
        expect(call.body).toMatchObject({
            baseEtag: 'etag-1',
            data: { title: 'Edited and left idle' },
        });
        // Autosave never touches the disk-backed save route.
        expect(mocks.put).not.toHaveBeenCalled();
    });

    it('resumes a provisional draft into the form', () => {
        renderEditor({ ...buildPayload(), provisionalAutosave: AUTOSAVE });

        const banner = screen.getByTestId('entry-autosave-banner');
        expect(banner).toHaveTextContent('Provisional draft auto-saved 5 minutes ago');

        fireEvent.click(within(banner).getByRole('button', { name: 'Resume draft' }));

        expect(titleInput().value).toBe('Autosaved title');
        expect(screen.queryByTestId('entry-autosave-banner')).not.toBeInTheDocument();
        expect(mocks.toast).toHaveBeenCalledWith('Resumed provisional auto-saved draft.');
    });

    it('marks a resumed provisional draft dirty so Cmd+S persists it', async () => {
        renderEditor({ ...buildPayload(), provisionalAutosave: AUTOSAVE });

        fireEvent.click(screen.getByRole('button', { name: 'Resume draft' }));
        expect(screen.getByText(/unsaved change/)).toBeInTheDocument();

        fireEvent.keyDown(window, { key: 's', metaKey: true });
        await waitFor(() => expect(mocks.put).toHaveBeenCalledTimes(1));
        expect(mocks.put.mock.calls[0][1]).toMatchObject({ data: { title: 'Autosaved title' } });
    });

    it('discards a provisional draft on the server and keeps the banner when that fails', async () => {
        let status = 500;
        fetchHandler = (url, init) =>
            url.endsWith('/entries/art-1/autosave') && init.method === 'DELETE'
                ? jsonResponse(status, {})
                : jsonResponse(404, {});
        renderEditor({ ...buildPayload(), provisionalAutosave: AUTOSAVE });

        fireEvent.click(screen.getByRole('button', { name: 'Discard auto-save' }));
        await waitFor(() =>
            expect(mocks.toastError).toHaveBeenCalledWith('Unable to discard provisional auto-save.'),
        );
        expect(screen.getByTestId('entry-autosave-banner')).toBeInTheDocument();
        expect(screen.getByRole('button', { name: 'Discard auto-save' })).not.toBeDisabled();

        status = 204;
        fireEvent.click(screen.getByRole('button', { name: 'Discard auto-save' }));
        await waitFor(() =>
            expect(screen.queryByTestId('entry-autosave-banner')).not.toBeInTheDocument(),
        );
        expect(mocks.toast).toHaveBeenCalledWith('Provisional auto-save discarded.');
        expect(titleInput().value).toBe('Deploying Zero-JS Sites');
        const deletes = fetchCallsTo('/autosave').filter((c) => c.init.method === 'DELETE');
        expect(deletes).toHaveLength(2);
    });

    it('hides the autosave banner in create mode', () => {
        renderEditor({ ...buildCreatePayload(), provisionalAutosave: AUTOSAVE });
        expect(screen.queryByTestId('entry-autosave-banner')).not.toBeInTheDocument();
    });
});

// ---------------------------------------------------------------------------
// 9. Localization & site switching
// ---------------------------------------------------------------------------

const LOCALE_EN_CURRENT: EntryLocale = {
    site: 'default',
    locale: 'en',
    code: 'EN',
    name: 'English',
    isOrigin: true,
    isCurrent: true,
    status: 'draft',
    entryId: 'art-1',
    editUrl: '/cp/collections/articles/entries/art-1',
};
const LOCALE_FR_MISSING: EntryLocale = {
    site: 'fr',
    locale: 'fr',
    code: 'FR',
    name: 'Français',
    isOrigin: false,
    isCurrent: false,
    status: null,
    entryId: null,
    editUrl: null,
};
const LOCALE_FR_EXISTING: EntryLocale = {
    ...LOCALE_FR_MISSING,
    status: 'draft',
    entryId: 'art-1-fr',
    editUrl: '/cp/collections/articles/entries/art-1-fr',
};

describe('Entries/Edit — creating localizations', () => {
    it('creates a missing localization and opens it', async () => {
        fetchHandler = (url) =>
            url.endsWith('/entries/art-1/localize/fr')
                ? jsonResponse(201, { editUrl: '/cp/collections/articles/entries/art-1-fr' })
                : jsonResponse(404, {});
        renderEditor({ ...buildPayload(), locales: [LOCALE_EN_CURRENT, LOCALE_FR_MISSING] });

        fireEvent.click(screen.getByTestId('localize-btn-fr'));

        await waitFor(() =>
            expect(mocks.visit).toHaveBeenCalledWith('/cp/collections/articles/entries/art-1-fr', {
                preserveScroll: true,
            }),
        );
        expect(mocks.toastSuccess).toHaveBeenCalledWith('Created FR localization.');
        expect(fetchCallsTo('/localize/fr')[0].init.method).toBe('POST');
    });

    it('reloads in place when the server does not return an edit URL', async () => {
        fetchHandler = (url) =>
            url.endsWith('/localize/fr')
                ? jsonResponse(200, { message: 'Localization queued.' })
                : jsonResponse(404, {});
        renderEditor({ ...buildPayload(), locales: [LOCALE_EN_CURRENT, LOCALE_FR_MISSING] });

        fireEvent.click(screen.getByTestId('localize-btn-fr'));

        await waitFor(() => expect(mocks.toastSuccess).toHaveBeenCalledWith('Localization queued.'));
        expect(mocks.visit).not.toHaveBeenCalled();
        expect(mocks.reload).toHaveBeenCalledTimes(1);
        await waitFor(() => expect(screen.getByTestId('localize-btn-fr')).not.toBeDisabled());
    });

    it('opens an existing localization on 409 and reports other failures', async () => {
        let mode: 'exists' | 'error' | 'network' = 'exists';
        fetchHandler = (url) => {
            if (!url.endsWith('/localize/fr')) return jsonResponse(404, {});
            if (mode === 'exists') {
                return jsonResponse(409, { existingEditUrl: '/cp/collections/articles/entries/art-1-fr' });
            }
            if (mode === 'error') return jsonResponse(500, {});
            throw new TypeError('offline');
        };
        renderEditor({ ...buildPayload(), locales: [LOCALE_EN_CURRENT, LOCALE_FR_MISSING] });

        fireEvent.click(screen.getByTestId('localize-btn-fr'));
        await waitFor(() =>
            expect(mocks.visit).toHaveBeenCalledWith('/cp/collections/articles/entries/art-1-fr', {
                preserveScroll: true,
            }),
        );
        expect(mocks.toast).toHaveBeenCalledWith('Localization already exists — opening it.');

        mode = 'error';
        await waitFor(() => expect(screen.getByTestId('localize-btn-fr')).not.toBeDisabled());
        fireEvent.click(screen.getByTestId('localize-btn-fr'));
        await waitFor(() =>
            expect(mocks.toastError).toHaveBeenCalledWith(
                'Unable to create localization (HTTP 500).',
            ),
        );

        mode = 'network';
        await waitFor(() => expect(screen.getByTestId('localize-btn-fr')).not.toBeDisabled());
        fireEvent.click(screen.getByTestId('localize-btn-fr'));
        await waitFor(() =>
            expect(mocks.toastError).toHaveBeenCalledWith('Network error while creating localization.'),
        );
    });

    it('hides the Localize action from users who cannot edit', () => {
        renderEditor(
            withPermissions(
                { ...buildPayload(), locales: [LOCALE_EN_CURRENT, LOCALE_FR_MISSING] },
                { canEdit: false },
            ),
        );
        expect(screen.getByTestId('localization-row-fr')).toHaveTextContent('Missing');
        expect(screen.queryByTestId('localize-btn-fr')).not.toBeInTheDocument();
    });
});

describe('Entries/Edit — site and locale switching', () => {
    it('switches locale from the section-tab locale menu when only one site is configured', async () => {
        renderEditor({ ...buildPayload(), locales: [LOCALE_EN_CURRENT, LOCALE_FR_EXISTING] });

        const trigger = screen.getByRole('button', { name: 'Switch locale: English' });
        expect(trigger).toHaveTextContent('FR');
        fireEvent.keyDown(trigger, { key: 'Enter' });

        const items = await screen.findAllByRole('menuitem');
        const english = items.find((item) => item.textContent?.includes('English'));
        const french = items.find((item) => item.textContent?.includes('Français'));
        expect(english).toHaveAttribute('data-disabled');
        fireEvent.click(french!);

        expect(mocks.visit).toHaveBeenCalledWith('/cp/collections/articles/entries/art-1-fr', {
            preserveScroll: true,
        });
    });

    it('uses the top-bar site switcher with multiple sites: opens sibling locales or switches site', async () => {
        pageProps = { ...baseSharedProps(), sites: [SITE_EN, SITE_FR, SITE_DE] };
        renderEditor({ ...buildPayload(), locales: [LOCALE_EN_CURRENT, LOCALE_FR_EXISTING] });

        // The tab-bar locale menu is replaced by the top-bar switcher.
        expect(screen.queryByRole('button', { name: /Switch locale/ })).not.toBeInTheDocument();

        const openSwitcher = async () => {
            fireEvent.keyDown(screen.getByTestId('topbar-site-switcher'), { key: 'Enter' });
            return screen.findByTestId('site-switcher-option-fr');
        };

        fireEvent.click(await openSwitcher());
        expect(mocks.visit).toHaveBeenCalledWith('/cp/collections/articles/entries/art-1-fr', {
            preserveScroll: true,
        });

        await openSwitcher();
        fireEvent.click(screen.getByTestId('site-switcher-option-de'));
        expect(mocks.post).toHaveBeenCalledWith(
            '/cp/sites/switch',
            { site: 'de' },
            { preserveScroll: true, preserveState: false },
        );

        await openSwitcher();
        fireEvent.click(screen.getByTestId('site-switcher-option-default'));
        expect(mocks.post).toHaveBeenCalledTimes(1);
        expect(mocks.visit).toHaveBeenCalledTimes(1);
    });

    it('keeps LocalizationPanel in place in the sidebar and makes the full row a link that preserves tab and scroll across locale switches', () => {
        const originPayload: EntryEditorPayload = {
            ...buildPayload(),
            locales: [LOCALE_EN_CURRENT, LOCALE_FR_EXISTING],
        };
        const frPayload: EntryEditorPayload = {
            ...buildPayload(),
            entry: {
                ...buildPayload().entry,
                id: 'art-1-fr',
                site: 'fr',
                originId: 'art-1',
                etag: 'etag-fr',
                data: { title: 'Sites sans JS', body: 'Corps traduit.', meta_title: 'Meta FR' },
            },
            submitUrl: '/cp/collections/articles/entries/art-1-fr',
            locales: [
                { ...LOCALE_EN_CURRENT, isCurrent: false },
                { ...LOCALE_FR_EXISTING, isCurrent: true },
            ],
            localization: {
                isLocalized: true,
                originEntryId: 'art-1',
                originSite: 'default',
                originCode: 'EN',
                originName: 'English',
                nonLocalizableFields: [],
                outdatedFields: [],
            },
        };

        const view = renderEditor(originPayload);

        // On origin entry, LocalizationPanel sits below Slug and Status in the inspector.
        const inspectorBefore = screen.getByTestId('entry-meta-inspector');
        const slugBefore = inspectorBefore.querySelector('#entry-slug')!;
        const panelBefore = within(inspectorBefore).getByTestId('localization-panel');
        expect(
            slugBefore.compareDocumentPosition(panelBefore) & Node.DOCUMENT_POSITION_FOLLOWING,
        ).toBeTruthy();

        // The entire FR row (including its site name) is a link with preserveScroll.
        const frRow = screen.getByTestId('localization-row-fr');
        expect(frRow.tagName).toBe('A');
        expect(frRow).toHaveAttribute('href', '/cp/collections/articles/entries/art-1-fr');
        expect(frRow).toHaveAttribute('data-preserve-scroll', 'true');
        expect(frRow.querySelectorAll('a')).toHaveLength(0);

        // Switch to the SEO section tab and scroll both the editor canvas and the right inspector.
        fireEvent.click(screen.getByRole('tab', { name: /SEO/ }));
        expect(screen.getByRole('tab', { name: /SEO/ })).toHaveAttribute('aria-selected', 'true');

        const canvasBefore = document.querySelector<HTMLDivElement>('[data-editor-canvas]')!;
        canvasBefore.scrollTop = 480;
        inspectorBefore.scrollTop = 160;

        // Click on the site name inside the FR row (not just the Published badge).
        fireEvent.click(within(frRow).getByText('Français'));

        // Simulate Inertia navigating to the FR localization (remounts via SlideoutStackProvider key).
        view.rerender(
            <TooltipProvider>
                <EntriesEdit {...frPayload} />
            </TooltipProvider>,
        );

        // Tab and scroll positions are preserved instead of resetting to tab 0 / top of page.
        expect(screen.getByRole('tab', { name: /SEO/ })).toHaveAttribute('aria-selected', 'true');
        const canvasAfter = document.querySelector<HTMLDivElement>('[data-editor-canvas]')!;
        const inspectorAfter = screen.getByTestId('entry-meta-inspector');
        expect(canvasAfter.scrollTop).toBe(480);
        expect(inspectorAfter.scrollTop).toBe(160);

        // LocalizationPanel stays in the exact same sidebar position below Slug (never jumps to top).
        const slugAfter = inspectorAfter.querySelector('#entry-slug')!;
        const panelAfter = within(inspectorAfter).getByTestId('localization-panel');
        expect(
            slugAfter.compareDocumentPosition(panelAfter) & Node.DOCUMENT_POSITION_FOLLOWING,
        ).toBeTruthy();

        // Origin row is now also a full-row link (no tiny ArrowUpRight icon) and preserves state going back.
        const enRow = screen.getByTestId('localization-row-default');
        expect(enRow.tagName).toBe('A');
        expect(enRow).toHaveAttribute('href', '/cp/collections/articles/entries/art-1');
        expect(enRow.querySelectorAll('a')).toHaveLength(0);

        canvasAfter.scrollTop = 310;
        inspectorAfter.scrollTop = 95;
        fireEvent.click(within(enRow).getByText('English'));

        view.rerender(
            <TooltipProvider>
                <EntriesEdit {...originPayload} />
            </TooltipProvider>,
        );

        expect(screen.getByRole('tab', { name: /SEO/ })).toHaveAttribute('aria-selected', 'true');
        expect(document.querySelector<HTMLDivElement>('[data-editor-canvas]')!.scrollTop).toBe(310);
        expect(screen.getByTestId('entry-meta-inspector').scrollTop).toBe(95);
    });

    it('routes the left-rail site switcher to the sibling localization while preserving tab and scroll', async () => {
        pageProps = { ...baseSharedProps(), sites: [SITE_EN, SITE_FR] };
        renderEditor({ ...buildPayload(), locales: [LOCALE_EN_CURRENT, LOCALE_FR_EXISTING] });

        fireEvent.click(screen.getByRole('tab', { name: /SEO/ }));
        const railSwitcher = screen.getByRole('button', { name: 'Switch site: Fieldnotes Journal' });
        fireEvent.keyDown(railSwitcher, { key: 'Enter' });

        const frItem = await screen.findByRole('menuitem', { name: /Fieldnotes FR/ });
        fireEvent.click(frItem);

        expect(mocks.visit).toHaveBeenCalledWith('/cp/collections/articles/entries/art-1-fr', {
            preserveScroll: true,
        });
    });

    it('does not leak preserved tab or scroll state when navigating to a different entry', () => {
        const originPayload: EntryEditorPayload = {
            ...buildPayload(),
            locales: [LOCALE_EN_CURRENT, LOCALE_FR_EXISTING],
        };
        const unrelatedPayload: EntryEditorPayload = {
            ...buildPayload(),
            entry: {
                ...buildPayload().entry,
                id: 'art-other',
                slug: 'another-entry',
                etag: 'etag-other',
            },
            locales: [
                { ...LOCALE_EN_CURRENT, entryId: 'art-other', editUrl: '/cp/collections/articles/entries/art-other' },
            ],
        };

        const view = renderEditor(originPayload);
        fireEvent.click(screen.getByRole('tab', { name: /SEO/ }));
        document.querySelector<HTMLDivElement>('[data-editor-canvas]')!.scrollTop = 400;
        fireEvent.click(screen.getByTestId('localization-row-fr'));

        view.rerender(
            <TooltipProvider>
                <EntriesEdit {...unrelatedPayload} />
            </TooltipProvider>,
        );

        expect(screen.getByRole('tab', { name: /Content/ })).toHaveAttribute('aria-selected', 'true');
        expect(document.querySelector<HTMLDivElement>('[data-editor-canvas]')!.scrollTop).toBe(0);
    });

    it('replays a blocked POST /cp/sites/switch visit with method and payload after confirming leave', () => {
        renderEditor({ ...buildPayload(), locales: [LOCALE_EN_CURRENT, LOCALE_FR_EXISTING] });
        editTitle('Unsaved title edit');

        const prevented = navigateAway('http://localhost/cp/sites/switch', false, {
            method: 'post',
            data: { site: 'de' },
            preserveScroll: true,
            preserveState: false,
        });
        expect(prevented).toHaveBeenCalledTimes(1);

        fireEvent.click(screen.getByRole('button', { name: 'Discard changes' }));
        expect(mocks.visit).toHaveBeenCalledWith('http://localhost/cp/sites/switch', {
            method: 'post',
            data: { site: 'de' },
            preserveScroll: true,
            preserveState: false,
            onFinish: expect.any(Function),
        });
    });

    it('displays the localized entry site in the left-rail site switcher instead of the stale session site', () => {
        pageProps = { ...baseSharedProps(), sites: [SITE_EN, SITE_FR], activeSite: SITE_EN };
        const frPayload: EntryEditorPayload = {
            ...buildPayload(),
            entry: {
                ...buildPayload().entry,
                id: 'art-1-fr',
                site: 'fr',
                originId: 'art-1',
            },
            locales: [
                { ...LOCALE_EN_CURRENT, isCurrent: false },
                { ...LOCALE_FR_EXISTING, isCurrent: true },
            ],
        };

        renderEditor(frPayload);

        expect(
            screen.getByRole('button', { name: 'Switch site: Fieldnotes FR' }),
        ).toBeInTheDocument();
    });

    it('binds 409 existingEntryId on duplicate localization creation so viewport state targets only that entry', async () => {
        fetchHandler = (url) =>
            url.endsWith('/localize/fr')
                ? jsonResponse(409, {
                      existingEntryId: 'art-1-fr',
                      editUrl: '/cp/collections/articles/entries/art-1-fr',
                  })
                : jsonResponse(404, {});

        const view = renderEditor({
            ...buildPayload(),
            locales: [LOCALE_EN_CURRENT, LOCALE_FR_MISSING],
        });
        fireEvent.click(screen.getByRole('tab', { name: /SEO/ }));
        document.querySelector<HTMLDivElement>('[data-editor-canvas]')!.scrollTop = 260;

        fireEvent.click(screen.getByTestId('localize-btn-fr'));
        await waitFor(() =>
            expect(mocks.visit).toHaveBeenCalledWith('/cp/collections/articles/entries/art-1-fr', {
                preserveScroll: true,
            }),
        );

        // Rendering the matching existingEntryId restores the SEO tab and scroll offset.
        view.rerender(
            <TooltipProvider>
                <EntriesEdit
                    {...buildPayload()}
                    entry={{
                        ...buildPayload().entry,
                        id: 'art-1-fr',
                        site: 'fr',
                        originId: 'art-1',
                    }}
                    locales={[
                        { ...LOCALE_EN_CURRENT, isCurrent: false },
                        { ...LOCALE_FR_EXISTING, isCurrent: true },
                    ]}
                />
            </TooltipProvider>,
        );
        expect(screen.getByRole('tab', { name: /SEO/ })).toHaveAttribute('aria-selected', 'true');
        expect(document.querySelector<HTMLDivElement>('[data-editor-canvas]')!.scrollTop).toBe(260);
    });
});

describe('Entries/Edit — translation review', () => {
    function localizedPayload(): EntryEditorPayload {
        const payload = buildPayload();
        return {
            ...payload,
            entry: {
                ...payload.entry,
                id: 'art-1-fr',
                site: 'fr',
                originId: 'art-1',
                etag: 'etag-fr',
                data: { title: 'Sites sans JS', body: 'Ancien corps.', meta_title: '' },
            },
            submitUrl: '/cp/collections/articles/entries/art-1-fr',
            locales: [
                { ...LOCALE_EN_CURRENT, isCurrent: false },
                { ...LOCALE_FR_EXISTING, isCurrent: true },
            ],
            localization: {
                isLocalized: true,
                originEntryId: 'art-1',
                originSite: 'default',
                originCode: 'EN',
                originUpdatedRelative: '1 hour ago',
                originUpdatedBy: 'Elena Vance',
                nonLocalizableFields: [],
                outdatedFields: [
                    {
                        handle: 'title',
                        label: 'Title',
                        fieldType: 'text',
                        originPrevious: 'Zero-JS Sites',
                        originCurrent: 'Deploying Zero-JS Sites',
                        originUpdatedAt: '2026-12-21T09:00:00Z',
                        originUpdatedRelative: '1 hour ago',
                    },
                    {
                        handle: 'body',
                        label: 'Body',
                        fieldType: 'markdown',
                        originPrevious: 'Old body.',
                        originCurrent: 'New body.',
                        originUpdatedAt: '2026-12-21T09:00:00Z',
                        originUpdatedRelative: '1 hour ago',
                    },
                ],
            },
        };
    }

    async function openTranslationDrawer() {
        fireEvent.click(screen.getByTestId('review-translation-changes-btn'));
        return screen.findByTestId('translation-changes-drawer');
    }

    it('saves edited translations, acknowledges checked fields, and reloads', async () => {
        fetchHandler = (url, init) => {
            if (url === '/cp/collections/articles/entries/art-1-fr' && init.method === 'PUT') {
                return jsonResponse(200, { etag: 'etag-fr-2' });
            }
            if (url.endsWith('/entries/art-1-fr/localization/acknowledge')) {
                return jsonResponse(200, {});
            }
            return jsonResponse(404, {});
        };
        mockPutResolution((options) => {
            options.onSuccess?.();
            options.onFinish?.();
        });
        renderEditor(localizedPayload());

        const drawer = await openTranslationDrawer();
        fireEvent.change(within(drawer).getByTestId('translation-input-title'), {
            target: { value: 'Déployer des sites sans JS' },
        });
        fireEvent.click(within(drawer).getByTestId('translation-ack-checkbox-title'));
        fireEvent.click(within(drawer).getByTestId('save-translation-btn'));

        await waitFor(() =>
            expect(mocks.toastSuccess).toHaveBeenCalledWith(
                'Saved translation and marked 1 field up to date.',
            ),
        );
        const [putCall] = fetchCallsTo('/entries/art-1-fr').filter((c) => c.init.method === 'PUT');
        expect(headerOf(putCall.init, 'If-Match')).toBe('"etag-fr"');
        expect(putCall.body).toMatchObject({
            site: 'fr',
            originId: 'art-1',
            expectedEtag: 'etag-fr',
            data: { title: 'Déployer des sites sans JS', body: 'Ancien corps.' },
        });
        expect(fetchCallsTo('/localization/acknowledge')[0].body).toEqual({ fields: ['title'] });
        expect(titleInput().value).toBe('Déployer des sites sans JS');
        expect(mocks.reload).toHaveBeenCalledTimes(1);
        await waitFor(() =>
            expect(screen.queryByTestId('translation-changes-drawer')).not.toBeInTheDocument(),
        );

        // The next regular save uses the etag returned by the translation save.
        editTitle('Another tweak');
        submitForm();
        await waitFor(() => expect(mocks.put).toHaveBeenCalledTimes(1));
        expect(mocks.put.mock.calls[0][2].headers).toEqual({ 'If-Match': '"etag-fr-2"' });
    });

    it('acknowledges fields without re-saving content when nothing was edited', async () => {
        fetchHandler = (url) =>
            url.endsWith('/localization/acknowledge')
                ? jsonResponse(200, {})
                : jsonResponse(404, {});
        renderEditor(localizedPayload());

        const drawer = await openTranslationDrawer();
        fireEvent.click(within(drawer).getByTestId('translation-ack-checkbox-title'));
        fireEvent.click(within(drawer).getByTestId('translation-ack-checkbox-body'));
        fireEvent.click(within(drawer).getByTestId('save-translation-btn'));

        await waitFor(() =>
            expect(mocks.toastSuccess).toHaveBeenCalledWith(
                'Saved translation and marked 2 fields up to date.',
            ),
        );
        expect(fetchCallsTo('/entries/art-1-fr').filter((c) => c.init.method === 'PUT')).toHaveLength(0);
        expect(fetchCallsTo('/localization/acknowledge')[0].body).toEqual({
            fields: ['title', 'body'],
        });
    });

    it('closes without any request when nothing was edited or acknowledged', async () => {
        renderEditor(localizedPayload());
        const drawer = await openTranslationDrawer();
        fireEvent.click(within(drawer).getByTestId('save-translation-btn'));
        await waitFor(() =>
            expect(screen.queryByTestId('translation-changes-drawer')).not.toBeInTheDocument(),
        );
        expect(fetchMock).not.toHaveBeenCalled();
    });

    it('opens the conflict modal when the translation save hits an etag mismatch', async () => {
        fetchHandler = (url, init) =>
            init.method === 'PUT' && url.endsWith('/entries/art-1-fr')
                ? jsonResponse(409, conflictResponseBody())
                : jsonResponse(404, {});
        renderEditor(localizedPayload());

        const drawer = await openTranslationDrawer();
        fireEvent.change(within(drawer).getByTestId('translation-input-title'), {
            target: { value: 'Titre local' },
        });
        fireEvent.click(within(drawer).getByTestId('save-translation-btn'));

        expect(await screen.findByTestId('conflict-409-modal')).toBeInTheDocument();
        expect(fetchCallsTo('/localization/acknowledge')).toHaveLength(0);
        expect(mocks.toastSuccess).not.toHaveBeenCalled();
    });

    it.each([
        {
            name: 'content save',
            handler: (_url: string, init: RequestInit) =>
                init.method === 'PUT' ? jsonResponse(500, {}) : jsonResponse(200, {}),
            edit: true,
            error: 'Unable to save translation (HTTP 500).',
        },
        {
            name: 'acknowledgement',
            handler: (url: string) =>
                url.endsWith('/acknowledge')
                    ? jsonResponse(403, { message: 'Not allowed to acknowledge.' })
                    : jsonResponse(404, {}),
            edit: false,
            error: 'Not allowed to acknowledge.',
        },
        {
            name: 'network',
            handler: () => {
                throw new TypeError('offline');
            },
            edit: false,
            error: 'Network error while saving translation.',
        },
    ])('reports a failed $name and keeps the drawer open', async ({ handler, edit, error }) => {
        fetchHandler = handler;
        renderEditor(localizedPayload());

        const drawer = await openTranslationDrawer();
        if (edit) {
            fireEvent.change(within(drawer).getByTestId('translation-input-title'), {
                target: { value: 'Titre local' },
            });
        }
        fireEvent.click(within(drawer).getByTestId('translation-ack-checkbox-title'));
        fireEvent.click(within(drawer).getByTestId('save-translation-btn'));

        await waitFor(() => expect(mocks.toastError).toHaveBeenCalledWith(error));
        expect(screen.getByTestId('translation-changes-drawer')).toBeInTheDocument();
        expect(mocks.reload).not.toHaveBeenCalled();
    });
});

// ---------------------------------------------------------------------------
// 10. Layout modes & preferences
// ---------------------------------------------------------------------------

describe('Entries/Edit — layout preferences', () => {
    it('restores a hidden inspector from localStorage and toggles it with the button and Cmd+\\', () => {
        window.localStorage.setItem('stoke-inspector-open', 'false');
        renderEditor();

        expect(screen.queryByTestId('entry-meta-inspector')).not.toBeInTheDocument();
        fireEvent.click(screen.getByRole('button', { name: 'Show meta inspector' }));
        expect(screen.getByTestId('entry-meta-inspector')).toBeInTheDocument();
        expect(window.localStorage.getItem('stoke-inspector-open')).toBe('true');

        fireEvent.keyDown(window, { key: '\\', ctrlKey: true });
        expect(screen.queryByTestId('entry-meta-inspector')).not.toBeInTheDocument();
        expect(screen.getByRole('button', { name: 'Show meta inspector' })).toHaveAttribute(
            'aria-pressed',
            'false',
        );
    });

    it('shows a live unsaved-change count in focus mode toggled with Cmd+.', () => {
        renderEditor();

        fireEvent.keyDown(window, { key: '.', metaKey: true });
        expect(screen.getByRole('button', { name: 'Exit focus mode' })).toBeInTheDocument();
        expect(screen.getByText('Saved · 2m ago')).toBeInTheDocument();

        editTitle('Focused writing');
        expect(screen.getByText('1 unsaved change')).toBeInTheDocument();

        fireEvent.keyDown(window, { key: '.', metaKey: true });
        expect(screen.queryByRole('button', { name: 'Exit focus mode' })).not.toBeInTheDocument();
        expect(screen.getByTestId('entry-meta-inspector')).toBeInTheDocument();
    });

    it('opens the mobile Details sheet with the inspector fields and closes it with Done', async () => {
        renderEditor();

        fireEvent.click(screen.getByRole('button', { name: 'Details' }));
        const sheet = await screen.findByRole('dialog', { name: 'Entry details' });
        expect(within(sheet).getByLabelText('Entry status')).toBeInTheDocument();
        expect(within(sheet).getByRole('button', { name: 'History' })).toBeInTheDocument();

        fireEvent.click(within(sheet).getByRole('button', { name: 'Done' }));
        await waitFor(() =>
            expect(screen.queryByRole('dialog', { name: 'Entry details' })).not.toBeInTheDocument(),
        );
    });

    it('renders the flat-file Markdown body editor when the blueprint has no body field', () => {
        const payload = buildPayload();
        renderEditor({
            ...payload,
            blueprint: {
                ...payload.blueprint,
                sections: [
                    {
                        key: 'main',
                        display: 'Content',
                        placement: 'main',
                        fields: [{ handle: 'title', display: 'Title', type: 'text', required: true }],
                    },
                ],
            },
            entry: { ...payload.entry, bodyMarkdown: 'Body stored below frontmatter.' },
        });

        expect(screen.getByLabelText('Body')).toBeInTheDocument();
        // A single-section blueprint renders no section tab bar.
        expect(screen.queryByRole('tab', { name: /Content/ })).not.toBeInTheDocument();
    });
});
