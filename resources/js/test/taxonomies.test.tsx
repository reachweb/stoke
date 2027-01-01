import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { TooltipProvider } from '@/components/ui/tooltip';
import { dispatchSaveShortcut, resetSaveScopeRegistryForTest } from '@/hooks/useHotkeys';
import { collectionIcon } from '@/lib/collectionIcon';
import TaxonomiesIndex, { type TaxonomiesIndexProps } from '@/pages/Taxonomies/Index';
import TaxonomiesList, { type TaxonomiesListProps } from '@/pages/Taxonomies/List';
import type { TaxonomyListRow, TaxonomyTermRow, TermEditorPayload, TermHolder } from '@/types/blueprint';
import type { SharedNavTaxonomy, SharedPageProps } from '@/types/inertia';

type BeforeListener = (event: {
    preventDefault: () => void;
    detail: { visit: { prefetch: boolean; only: string[] } };
}) => void;

const { routerMock, toastMock, beforeListeners } = vi.hoisted(() => ({
    routerMock: {
        visit: vi.fn(),
        get: vi.fn(),
        post: vi.fn(),
        reload: vi.fn(),
        replace: vi.fn(),
    },
    toastMock: { success: vi.fn(), error: vi.fn(), warning: vi.fn() },
    beforeListeners: new Set<unknown>(),
}));

const COLLECTIONS = [
    { handle: 'articles', title: 'Articles' },
    { handle: 'docs', title: 'Docs' },
];
const NAV: SharedNavTaxonomy[] = [
    { handle: 'tags', title: 'Tags', termCount: 28 },
    { handle: 'series', title: 'Series', termCount: 4 },
];
let navTaxonomies: SharedNavTaxonomy[] = NAV;

function sharedProps(): SharedPageProps {
    const site = {
        handle: 'default',
        name: 'Fieldnotes Journal',
        locale: 'en',
        urlPrefix: '/',
        domain: 'fieldnotes.dev',
        monogram: 'FF',
        isDefault: true,
    };
    return {
        brand: { name: 'Stoke', accentHex: '#1B1B1F', cpPrefix: '/cp', version: '0.2.1' },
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
            collections: [{ handle: 'articles', title: 'Articles', entryCount: 42 }],
            taxonomies: navTaxonomies,
            globals: [],
            navigationsCount: 0,
            assetsCount: 0,
            git: { enabled: false, branch: '', ahead: 0, syncedLabel: '' },
        },
        sites: [site],
        activeSite: site,
        flash: {},
        aiPendingCount: 0,
        errors: {},
    };
}

vi.mock('sonner', () => ({ toast: Object.assign(vi.fn(), toastMock) }));

vi.mock('@inertiajs/react', () => ({
    Head: () => null,
    Link: ({ href, children, ...rest }: { href: string; children: React.ReactNode }) => (
        <a href={href} {...rest}>
            {children}
        </a>
    ),
    usePage: () => ({ props: sharedProps(), flash: {} }),
    router: {
        ...routerMock,
        on: (_event: string, listener: unknown) => {
            beforeListeners.add(listener);
            return () => beforeListeners.delete(listener);
        },
    },
}));

const fetchMock = vi.fn<(input: RequestInfo | URL, init?: RequestInit) => Promise<Response>>();

function json(body: unknown, status = 200): Response {
    return new Response(JSON.stringify(body), {
        status,
        headers: { 'Content-Type': 'application/json' },
    });
}

function calls(method: string) {
    return fetchMock.mock.calls
        .filter(([, init]) => (init?.method ?? 'GET').toUpperCase() === method)
        .map(([url, init]) => ({
            url: String(url),
            body: init?.body ? (JSON.parse(String(init.body)) as Record<string, unknown>) : null,
            precognition: new Headers(init?.headers).get('Precognition') === 'true',
        }));
}

function listRow(patch: Partial<TaxonomyListRow> = {}): TaxonomyListRow {
    return {
        handle: 'tags',
        title: 'Tags',
        sourcePath: 'taxonomies/tags',
        route: '/tags/{slug}',
        termCount: 28,
        entryCount: 47,
        collections: COLLECTIONS,
        blueprintHandle: 'tag',
        updatedLabel: '2h ago',
        indexUrl: '/cp/taxonomies/tags',
        canManage: true,
        canConfigure: true,
        ...patch,
    };
}

function termRow(title: string, entryCount: number): TaxonomyTermRow {
    const slug = title.toLowerCase();
    return {
        id: `tags:default:${slug}`,
        slug,
        title,
        uri: `/tags/${slug}`,
        entryCount,
        unused: entryCount === 0,
        usedIn: entryCount ? [{ handle: 'articles', title: 'Articles', count: entryCount }] : [],
        updatedAt: '2026-12-20T12:00:00Z',
        updatedLabel: 'Dec 20, 12:00',
        updatedRelative: '2d ago',
        sourcePath: `content/taxonomies/tags/${slug}.yaml`,
        editUrl: `/cp/taxonomies/tags/terms/${slug}?site=default`,
    };
}

function termPayload(title: string, entryCount: number, listed = entryCount): TermEditorPayload {
    const row = termRow(title, entryCount);
    return {
        term: {
            id: row.id,
            slug: row.slug,
            title,
            taxonomy: 'tags',
            site: 'default',
            uri: `/tags/${row.slug}`,
            sourcePath: row.sourcePath,
            etag: 'etag-1',
            data: { title, description: 'Old' },
            entryCount,
            slugLocked: entryCount > 0,
            updatedLabel: '2d ago',
        },
        taxonomy: { handle: 'tags', title: 'Tags', singularTitle: 'Tag', route: '/tags/{slug}' },
        blueprint: {
            key: 'taxonomies/tags/tag',
            handle: 'tag',
            namespace: 'taxonomies/tags',
            title: 'Tag',
            sections: [
                {
                    key: 'main',
                    display: 'Main',
                    placement: 'main',
                    fields: [
                        { handle: 'title', display: 'Title', type: 'text', required: true },
                        { handle: 'description', display: 'Description', type: 'textarea' },
                    ],
                },
            ],
        },
        jsonSchema: {
            type: 'object',
            properties: { title: { type: 'string', minLength: 1 } },
            required: ['title'],
        },
        hydratedRelations: { entries: {}, terms: {}, assets: {} },
        usedBy: Array.from({ length: listed }, (_, i) => ({
            entryId: `entry-${i}`,
            title: `Entry ${i}`,
            collection: 'articles',
            collectionTitle: 'Articles',
            status: 'published',
            editUrl: `/cp/collections/articles/entries/entry-${i}`,
            inheritedFrom: null,
        })),
        usedByCollections: row.usedIn,
        usedByGlobals: [],
        canManage: true,
        updateUrl: row.editUrl,
    };
}

const SITE_GLOBAL: TermHolder = {
    kind: 'global',
    handle: 'site',
    title: 'Site settings',
    site: 'default',
    termSlugs: ['kubernetes'],
    editUrl: '/cp/globals/site',
};

const OTHER_TERM: TermHolder = {
    kind: 'term',
    handle: 'site',
    title: 'K3s',
    site: 'default',
    termSlugs: ['kubernetes'],
    editUrl: '/cp/taxonomies/tools?q=k3s',
};
const fieldDefault = (blueprint: string): TermHolder => ({
    kind: 'default',
    handle: 'site',
    title: `Main tag in ${blueprint}`,
    site: '',
    termSlugs: ['kubernetes'],
    editUrl: `/cp/blueprints/collections/${blueprint}`,
});

function renderList(patch: Partial<TaxonomiesListProps> = {}) {
    const taxonomies = patch.taxonomies ?? [
        listRow(),
        listRow({
            handle: 'series',
            title: 'Series',
            sourcePath: 'taxonomies/series',
            route: null,
            termCount: 1,
            entryCount: 0,
            collections: [],
            indexUrl: '/cp/taxonomies/series',
            canManage: false,
            canConfigure: false,
        }),
    ];
    return render(
        <TooltipProvider>
            <TaxonomiesList
                taxonomies={taxonomies}
                totalCount={taxonomies.length}
                canCreate
                createUrl="/cp/taxonomies"
                collectionOptions={COLLECTIONS}
                {...patch}
            />
        </TooltipProvider>,
    );
}

function indexElement(
    patch: Partial<TaxonomiesIndexProps['taxonomy']> = {},
    collectionOptions = COLLECTIONS,
) {
    return (
        <TooltipProvider>
            <TaxonomiesIndex
                taxonomy={{
                    handle: 'tags',
                    title: 'Tags',
                    singularTitle: 'Tag',
                    route: null,
                    usedBySummary: 'Used by Articles',
                    collections: [COLLECTIONS[0]],
                    indexUrl: '/cp/taxonomies/tags',
                    createTermUrl: '/cp/api/taxonomies/tags/terms',
                    canManage: true,
                    canConfigure: true,
                    updateUrl: '/cp/taxonomies/tags',
                    bulkUrl: '/cp/taxonomies/tags/bulk',
                    blueprintUrl: '/cp/blueprints/taxonomies/tags/tag',
                    etag: 'tax-etag',
                    linkedCollections: ['articles'],
                    deletable: false,
                    deleteBlockers: { entryCount: 2, fields: [], globals: [] },
                    ...patch,
                }}
                terms={{
                    items: [termRow('Rust', 2), termRow('Kubernetes', 0)],
                    total: 2,
                    page: 1,
                    perPage: 14,
                    totalPages: 1,
                    hasPrev: false,
                    hasNext: false,
                }}
                filters={{
                    q: '',
                    collection: 'all',
                    usage: 'all',
                    site: 'default',
                    sort: 'entries',
                    dir: 'desc',
                    page: 1,
                    perPage: 14,
                }}
                totalInTaxonomy={2}
                collectionOptions={collectionOptions}
            />
        </TooltipProvider>
    );
}

const renderIndex = (...args: Parameters<typeof indexElement>) => render(indexElement(...args));

/** jsdom applies no media queries, so both the table and the mobile rows render. */
const openRust = () => fireEvent.click(screen.getAllByRole('button', { name: 'Edit Rust' })[0]);

async function openMenu(term: string) {
    await userEvent.click(screen.getAllByRole('button', { name: `Actions for ${term}` })[0]);
}

/** Fires Inertia's `before` event; returns whether a listener cancelled the visit. */
function firesBefore(only: string[] = []): boolean {
    let prevented = false;
    for (const listener of [...beforeListeners] as BeforeListener[]) {
        listener({
            preventDefault: () => {
                prevented = true;
            },
            detail: { visit: { prefetch: false, only } },
        });
    }
    return prevented;
}

/** Visits that the page's own guard did not cancel, as a real router would run them. */
let completedVisits: string[] = [];

beforeEach(() => {
    window.localStorage.clear();
    window.history.replaceState(null, '', '/cp/taxonomies/tags');
    navTaxonomies = NAV;
    beforeListeners.clear();
    resetSaveScopeRegistryForTest();
    [...Object.values(routerMock), ...Object.values(toastMock)].forEach((fn) => fn.mockReset());
    completedVisits = [];
    routerMock.visit.mockImplementation((url: string) => {
        if (!firesBefore()) completedVisits.push(url);
    });
    fetchMock.mockReset();
    vi.stubGlobal('fetch', fetchMock);
});

afterEach(() => {
    vi.unstubAllGlobals();
});

describe('Taxonomies index', () => {
    it('lists usage, the default route and permitted row actions', () => {
        renderList();
        const table = within(screen.getByRole('table'));
        const tags = within(table.getByRole('link', { name: /^Tags/ }).closest('tr')!);
        expect(tags.getByText('/tags/{slug}')).toBeInTheDocument();
        expect(tags.getByText('28 terms')).toBeInTheDocument();
        expect(tags.getByText('47 entries')).toBeInTheDocument();
        expect(tags.getByRole('link', { name: 'Docs' })).toHaveAttribute(
            'href',
            '/cp/collections/docs',
        );
        expect(tags.getByRole('link', { name: 'New term in Tags' })).toHaveAttribute(
            'href',
            '/cp/taxonomies/tags?new=1',
        );
        expect(tags.getByRole('link', { name: 'Configure Tags' })).toHaveAttribute(
            'href',
            '/cp/taxonomies/tags?configure=1',
        );

        const series = within(table.getByRole('link', { name: /^Series/ }).closest('tr')!);
        expect(series.getByTitle('Default route')).toHaveTextContent('/series/{slug}');
        expect(series.getByText('Not used yet')).toBeInTheDocument();
        expect(series.getByText('1 term')).toBeInTheDocument();
        expect(series.queryByRole('link', { name: /New term|Configure/ })).toBeNull();
        expect(screen.queryByText(/No public route/)).toBeNull();
    });

    it('collapses long collection lists into a count', () => {
        renderList({
            taxonomies: [
                listRow({
                    collections: ['a', 'b', 'c', 'd'].map((h) => ({ handle: h, title: `Col ${h}` })),
                }),
            ],
        });
        expect(screen.getAllByTitle('Col c, Col d')[0]).toHaveTextContent('+2');
    });

    it('filters by title, route and collection, and recovers from no matches', () => {
        renderList();
        const input = screen.getByRole('searchbox', { name: 'Filter taxonomies' });
        fireEvent.change(input, { target: { value: 'docs' } });
        const table = within(screen.getByRole('table'));
        expect(table.getByRole('link', { name: /^Tags/ })).toBeInTheDocument();
        expect(table.queryByRole('link', { name: /^Series/ })).toBeNull();

        fireEvent.change(input, { target: { value: 'zzz' } });
        expect(screen.getByText('No taxonomies match “zzz”.')).toBeInTheDocument();
        fireEvent.click(screen.getAllByRole('button', { name: 'Clear filter' })[1]);
        expect(screen.getByRole('table')).toBeInTheDocument();
    });

    it('shows the empty state, with the action only for people who can create', () => {
        navTaxonomies = [];
        const { unmount } = renderList({ taxonomies: [] });
        expect(screen.getByText('No taxonomies yet.')).toBeInTheDocument();
        expect(screen.getByText('create_taxonomy')).toBeInTheDocument();
        expect(screen.getByRole('button', { name: 'New Taxonomy' })).toBeInTheDocument();
        unmount();
        renderList({ taxonomies: [], canCreate: false });
        expect(screen.queryByRole('button', { name: 'New Taxonomy' })).toBeNull();
    });

    it('creates a taxonomy without saving the default route', async () => {
        fetchMock.mockImplementation(async () =>
            json({ ok: true, indexUrl: '/cp/taxonomies/industries', message: 'Created.' }, 201),
        );
        renderList();
        fireEvent.click(screen.getAllByRole('button', { name: 'New Taxonomy' })[0]);
        const dialog = within(screen.getByRole('dialog', { name: 'Create taxonomy' }));
        fireEvent.change(dialog.getByLabelText('Title'), { target: { value: 'Industries' } });
        expect(dialog.getByLabelText('Handle')).toHaveValue('industries');
        expect(dialog.getByLabelText('Route pattern')).toHaveValue('');
        expect(dialog.getByLabelText('Route pattern')).toHaveAttribute(
            'placeholder',
            '/industries/{slug}',
        );
        expect(dialog.getByText('Leave empty to use /industries/{slug}.')).toBeInTheDocument();
        expect(
            dialog.getByText('Choosing a collection adds an Industries field to its entries.'),
        ).toBeInTheDocument();
        fireEvent.click(dialog.getByRole('checkbox', { name: 'Articles' }));
        fireEvent.click(dialog.getByRole('checkbox', { name: 'Docs' }));
        fireEvent.click(dialog.getByRole('checkbox', { name: 'Articles' }));
        fireEvent.click(dialog.getByRole('button', { name: 'Create taxonomy' }));

        await waitFor(() =>
            expect(routerMock.visit).toHaveBeenCalledWith('/cp/taxonomies/industries'),
        );
        expect(calls('POST')).toEqual([
            {
                url: '/cp/taxonomies',
                body: { title: 'Industries', handle: 'industries', route: null, collections: ['docs'] },
                precognition: false,
            },
        ]);
    });

    it('validates locally, on blur, and from the server', async () => {
        fetchMock.mockImplementation(async (_url, init) =>
            new Headers(init?.headers).get('Precognition')
                ? json({ errors: { handle: ['Taxonomy already exists.'] } }, 422)
                : json({ message: 'You need more permissions.' }, 403),
        );
        renderList();
        fireEvent.click(screen.getAllByRole('button', { name: 'New Taxonomy' })[0]);
        const dialog = within(screen.getByRole('dialog'));
        const submit = dialog.getByRole('button', { name: 'Create taxonomy' });
        fireEvent.click(submit);
        expect(dialog.getByText('Title is required.')).toBeInTheDocument();
        expect(dialog.getByLabelText('Title')).toBeInvalid();
        expect(dialog.getByLabelText('Title')).toHaveAccessibleDescription('Title is required.');
        expect(calls('POST')).toHaveLength(0);

        fireEvent.change(dialog.getByLabelText('Title'), { target: { value: 'Tags' } });
        fireEvent.change(dialog.getByLabelText('Handle'), { target: { value: 'My Tags!' } });
        expect(dialog.getByLabelText('Handle')).toHaveValue('mytags');
        fireEvent.blur(dialog.getByLabelText('Handle'));
        expect(await dialog.findByText('Taxonomy already exists.')).toBeInTheDocument();
        expect(calls('POST')[0].precognition).toBe(true);

        fireEvent.click(submit);
        expect(await dialog.findByText('You need more permissions.')).toBeInTheDocument();
        expect(routerMock.visit).not.toHaveBeenCalled();
    });
});

describe('Taxonomies index dialogs', () => {
    it('shows server errors that have no field', async () => {
        fetchMock.mockImplementation(async () =>
            json({ errors: { payload: ['Invalid JSON payload.'], title: ['Too long.'] } }, 422),
        );
        renderList();
        fireEvent.click(screen.getAllByRole('button', { name: 'New Taxonomy' })[0]);
        const dialog = within(screen.getByRole('dialog'));
        fireEvent.change(dialog.getByLabelText('Title'), { target: { value: 'Topics' } });
        fireEvent.click(dialog.getByRole('button', { name: 'Create taxonomy' }));
        expect(await dialog.findByText('Invalid JSON payload.')).toBeInTheDocument();
        expect(dialog.getByText('Too long.')).toBeInTheDocument();
    });

    it('returns focus to the button after cancelling', async () => {
        const list = renderList();
        const button = screen.getAllByRole('button', { name: 'New Taxonomy' })[0];
        fireEvent.click(button);
        fireEvent.click(screen.getByRole('button', { name: /Cancel/ }));
        await waitFor(() => expect(button).toHaveFocus());
        list.unmount();

        renderIndex();
        const newTag = screen.getByRole('button', { name: 'New Tag' });
        fireEvent.click(newTag);
        fireEvent.click(screen.getByRole('button', { name: /Cancel/ }));
        await waitFor(() => expect(newTag).toHaveFocus());
    });
});

describe('Taxonomies rail', () => {
    it('links to the index and lists taxonomies in the submenu', () => {
        renderIndex();
        const rail = within(screen.getByRole('navigation', { name: 'Primary studio navigation' }));
        expect(rail.getByRole('link', { name: /^Taxonomies/ })).toHaveAttribute(
            'href',
            '/cp/taxonomies',
        );
        expect(rail.getByRole('link', { name: /^Tags/ })).toHaveAttribute('aria-current', 'page');
        expect(rail.getByRole('link', { name: /^Taxonomies/ })).not.toHaveAttribute('aria-current');
        fireEvent.click(rail.getByRole('button', { name: 'Collapse Taxonomies' }));
        expect(rail.queryByRole('link', { name: /^Tags/ })).toBeNull();
        expect(rail.getByRole('button', { name: 'Collapse Collections' })).toBeInTheDocument();
        expect(rail.getByRole('link', { name: /^Articles/ })).toHaveAttribute(
            'href',
            '/cp/collections/articles',
        );
    });

    it('opens a flyout from the collapsed rail', () => {
        window.localStorage.setItem('stoke-rail-collapsed', 'true');
        renderList();
        fireEvent.click(screen.getByRole('button', { name: 'Taxonomies' }));
        expect(screen.getByRole('link', { name: /All taxonomies/ })).toHaveAttribute(
            'aria-current',
            'page',
        );
    });

    it('uses a plain row when there are no taxonomies', () => {
        navTaxonomies = [];
        renderList({ taxonomies: [] });
        const rail = within(screen.getByRole('navigation', { name: 'Primary studio navigation' }));
        expect(rail.getByRole('link', { name: /^Taxonomies/ })).toHaveAttribute(
            'href',
            '/cp/taxonomies',
        );
        expect(rail.queryByRole('button', { name: /Taxonomies/ })).toBeNull();
    });
});

describe('Taxonomy terms page', () => {
    it('opens the create dialog from ?new=1 and drops the parameter', () => {
        window.history.replaceState(null, '', '/cp/taxonomies/tags?new=1&q=ru');
        renderIndex();
        expect(screen.getByRole('dialog', { name: 'New Tag' })).toBeInTheDocument();
        expect(routerMock.replace).toHaveBeenCalledWith(
            expect.objectContaining({ url: '/cp/taxonomies/tags?q=ru' }),
        );
    });

    it('opens settings from ?configure=1 only with permission', () => {
        window.history.replaceState(null, '', '/cp/taxonomies/tags?configure=1');
        const { unmount } = renderIndex({ canConfigure: false });
        expect(screen.queryByRole('dialog')).toBeNull();
        expect(screen.queryByRole('button', { name: 'Configure' })).toBeNull();
        unmount();
        renderIndex();
        expect(screen.getByRole('dialog', { name: /Configure taxonomy/ })).toBeInTheDocument();
    });

    it('offers only viewing without manage permission', async () => {
        renderIndex({ canManage: false });
        expect(screen.queryByRole('checkbox')).toBeNull();
        expect(screen.getAllByRole('button', { name: 'View Rust' }).length).toBeGreaterThan(0);
        await openMenu('Rust');
        expect(screen.getByRole('menuitem', { name: 'View' })).toBeInTheDocument();
        expect(screen.queryByRole('menuitem', { name: 'Delete' })).toBeNull();
    });

    it('opens the entries of a term from the row menu', async () => {
        renderIndex();
        await openMenu('Rust');
        await userEvent.click(screen.getByRole('menuitem', { name: /View entries/ }));
        expect(routerMock.visit).toHaveBeenCalledWith('/cp/collections/articles?q=rust');
    });
});

describe('Term slideout', () => {
    it('edits Blueprint fields, saves with ⌘S and refreshes the page', async () => {
        fetchMock.mockImplementation(async (_url, init) =>
            init?.method === 'PUT'
                ? json({ ok: true, message: 'Saved.' })
                : json(termPayload('Rust', 2)),
        );
        renderIndex();
        openRust();
        const dialog = within(await screen.findByRole('dialog', { name: 'Edit Tag · Rust' }));
        const description = await dialog.findByLabelText('Description');
        expect(dialog.getByLabelText('Slug')).toHaveAttribute('readonly');
        expect(dialog.getByText(/Locked because 2 entries use this tag/)).toBeInTheDocument();
        expect(dialog.getByRole('link', { name: /\/tags\/rust/ })).toHaveAttribute(
            'href',
            '/tags/rust',
        );
        expect(dialog.getByText('Used by 2 entries')).toBeInTheDocument();

        fireEvent.change(description, { target: { value: 'New' } });
        expect(await dialog.findByText('1 unsaved change')).toBeInTheDocument();
        await dispatchSaveShortcut();

        await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
        expect(calls('PUT')).toEqual([
            {
                url: '/cp/taxonomies/tags/terms/rust?site=default',
                body: {
                    slug: 'rust',
                    data: { title: 'Rust', description: 'New' },
                    etag: 'etag-1',
                },
                precognition: false,
            },
        ]);
        expect(routerMock.reload).toHaveBeenCalledWith({
            only: expect.arrayContaining(['terms', 'totalInTaxonomy', 'nav']) as string[],
        });
    });

    it('shows field errors and a conflict without losing the edits', async () => {
        const responses = [
            json({ errors: { 'data.title': ['Title is taken.'], slug: ['Slug is taken.'] } }, 422),
            json({ error: 'etag_mismatch' }, 409),
        ];
        fetchMock.mockImplementation(async (_url, init) =>
            init?.method === 'PUT' ? responses.shift()! : json(termPayload('Kubernetes', 0)),
        );
        renderIndex();
        fireEvent.click(screen.getAllByRole('button', { name: 'Edit Kubernetes' })[0]);
        const dialog = within(await screen.findByRole('dialog'));
        const slug = await dialog.findByLabelText('Slug');
        expect(dialog.getByText('No entries use this term yet.')).toBeInTheDocument();
        fireEvent.change(slug, { target: { value: 'K8s Cluster' } });
        fireEvent.blur(slug);
        expect(slug).toHaveValue('k8s-cluster');

        fireEvent.click(dialog.getByRole('button', { name: /Save/ }));
        expect(await dialog.findByText('Title is taken.')).toBeInTheDocument();
        expect(dialog.getByText('Slug is taken.')).toBeInTheDocument();
        expect(slug).toBeInvalid();
        expect(slug).toHaveAccessibleDescription('Slug is taken.');
        expect(toastMock.error).toHaveBeenCalledWith('2 fields need attention.');

        fireEvent.change(dialog.getByLabelText(/Title/), { target: { value: 'K8s' } });
        fireEvent.change(slug, { target: { value: 'k8s' } });
        fireEvent.click(dialog.getByRole('button', { name: /Save/ }));
        expect(await dialog.findByText(/Someone changed this tag/)).toBeInTheDocument();
        expect(slug).toHaveValue('k8s');

        fireEvent.click(dialog.getByRole('button', { name: 'Load the latest version' }));
        await waitFor(() => expect(dialog.getByLabelText('Slug')).toHaveValue('kubernetes'));
        expect(dialog.queryByText(/Someone changed this tag/)).toBeNull();
    });

    it('asks before closing or leaving with unsaved changes', async () => {
        fetchMock.mockImplementation(async () => json(termPayload('Rust', 2)));
        renderIndex();
        openRust();
        fireEvent.change(await screen.findByLabelText('Description'), { target: { value: 'New' } });
        await waitFor(() => expect(beforeListeners.size).toBe(1));

        expect(firesBefore(['terms'])).toBe(false);
        expect(firesBefore()).toBe(true);
        expect(await screen.findByText('Discard unsaved changes?')).toBeInTheDocument();
        fireEvent.click(screen.getByRole('button', { name: 'Discard Changes' }));
        await waitFor(() => expect(screen.queryByLabelText('Description')).toBeNull());
        await waitFor(() => expect(beforeListeners.size).toBe(0));
    });

    it('reports a failed load and retries', async () => {
        fetchMock
            .mockResolvedValueOnce(json({ message: 'Term not found.' }, 404))
            .mockResolvedValueOnce(json({ ...termPayload('Rust', 30, 20), canManage: false }));
        renderIndex();
        openRust();
        expect(await screen.findByText('Term not found.')).toBeInTheDocument();
        fireEvent.click(screen.getByRole('button', { name: 'Try again' }));
        expect(await screen.findByText(/^and\s+10 more entries$/)).toBeInTheDocument();
        // View-only: no save or delete.
        expect(screen.queryByRole('button', { name: /Save|Delete tag/ })).toBeNull();
    });

    it('shows errors that belong to no field at the top', async () => {
        fetchMock.mockImplementation(async (_url, init) =>
            init?.method === 'PUT'
                ? json({ errors: { data: ['The term is too large.'], 'data.title': ['Bad.'] } }, 422)
                : json(termPayload('Rust', 2)),
        );
        renderIndex();
        openRust();
        await screen.findByLabelText('Description');
        fireEvent.click(screen.getByRole('button', { name: /Save/ }));
        expect(await screen.findByText('The term is too large.')).toBeInTheDocument();
        expect(screen.getByText('Bad.')).toBeInTheDocument();
        expect(toastMock.error).toHaveBeenCalledWith('1 field needs attention.');
    });

    it('names the globals and translations that use the term', async () => {
        const inherited = termPayload('Rust', 1);
        inherited.usedBy[0].inheritedFrom = {
            entryId: 'en',
            title: 'Hello',
            editUrl: '/cp/collections/articles/entries/en',
        };
        const replies = [
            {
                ...termPayload('Kubernetes', 0),
                term: { ...termPayload('Kubernetes', 0).term, slugLocked: true },
                usedByGlobals: [SITE_GLOBAL],
            },
            { ...inherited, usedByGlobals: [SITE_GLOBAL] },
        ];
        fetchMock.mockImplementation(async () => json(replies.shift()));
        renderIndex();
        openRust();
        expect(
            await screen.findByText(/^Locked because 1 global uses this tag\./),
        ).toBeInTheDocument();
        expect(screen.getByRole('link', { name: 'Site settings' })).toHaveAttribute(
            'href',
            '/cp/globals/site',
        );
        expect(screen.queryByText(/No entries use/)).toBeNull();
        fireEvent.click(screen.getByRole('button', { name: 'Close slideout' }));
        await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());

        openRust();
        expect(
            await screen.findByText(/^Locked because 1 entry and 1 global use this tag\./),
        ).toBeInTheDocument();
        expect(screen.getByText('Inherited from Hello')).toBeInTheDocument();
    });

    it('says when some entries are hidden from the user', async () => {
        fetchMock.mockImplementation(async () => json(termPayload('Rust', 5, 2)));
        renderIndex();
        openRust();
        expect(await screen.findByText(/3 more entries you can’t view/)).toBeInTheDocument();
    });

    it('keeps the term edits while an entry is stacked on top', async () => {
        fetchMock.mockImplementation(async (url) =>
            String(url).includes('/entries/')
                ? json({ message: 'Entry unavailable.' }, 500)
                : json(termPayload('Rust', 2)),
        );
        renderIndex();
        openRust();
        fireEvent.change(await screen.findByLabelText('Description'), {
            target: { value: 'My edit' },
        });
        const entryRow = screen.getByRole('button', { name: /Entry 1/ });
        fireEvent.click(entryRow);
        expect(await screen.findByText('Entry unavailable.')).toBeInTheDocument();
        expect(calls('GET').at(-1)?.url).toBe('/cp/collections/articles/entries/entry-1');

        // Leaving asks about the term, which has the edits, not about the clean entry on top.
        let prevented = false;
        act(() => {
            prevented = firesBefore();
        });
        expect(prevented).toBe(true);
        expect(await screen.findByRole('alertdialog')).toHaveTextContent('Edit Tag · Rust');
        fireEvent.click(screen.getByRole('button', { name: 'Keep Editing' }));
        await waitFor(() => expect(screen.queryByRole('alertdialog')).toBeNull());

        fireEvent.click(screen.getByRole('button', { name: 'Close slideout' }));
        await waitFor(() => expect(screen.queryByText('Entry unavailable.')).toBeNull());
        expect(screen.getByLabelText('Description')).toHaveValue('My edit');
        expect(calls('GET').filter(({ url }) => url.includes('/terms/'))).toHaveLength(1);
        await waitFor(() => expect(entryRow).toHaveFocus());
    });

    it('returns focus to the row menu button', async () => {
        fetchMock.mockImplementation(async () => json(termPayload('Rust', 2)));
        renderIndex();
        await openMenu('Rust');
        await userEvent.click(screen.getByRole('menuitem', { name: 'Edit' }));
        await screen.findByLabelText('Description');
        fireEvent.click(screen.getByRole('button', { name: 'Close slideout' }));
        await waitFor(() =>
            expect(screen.getAllByRole('button', { name: 'Actions for Rust' })[0]).toHaveFocus(),
        );
    });

    it('does not save behind the delete confirmation', async () => {
        fetchMock.mockImplementation(async () => json(termPayload('Kubernetes', 0)));
        renderIndex();
        fireEvent.click(screen.getAllByRole('button', { name: 'Edit Kubernetes' })[0]);
        fireEvent.change(await screen.findByLabelText('Slug'), { target: { value: 'k8s' } });
        await screen.findByText('1 unsaved change');
        const deleteButton = screen.getByRole('button', { name: 'Delete tag…' });
        fireEvent.click(deleteButton);
        const dialog = within(await screen.findByRole('alertdialog'));
        await dialog.findByText(/No entries use it/);
        await act(async () => {
            dispatchSaveShortcut();
        });
        expect(calls('PUT')).toHaveLength(0);
        fireEvent.click(dialog.getByRole('button', { name: /Cancel/ }));
        await waitFor(() => expect(deleteButton).toHaveFocus());
        await act(async () => {
            dispatchSaveShortcut();
        });
        await waitFor(() => expect(calls('PUT')).toHaveLength(1));
    });
});

describe('Deleting terms', () => {
    it('lists entries and removes the term from them by default', async () => {
        fetchMock.mockImplementation(async (_url, init) =>
            init?.method === 'POST' ? json({ ok: true, deleted: 1 }) : json(termPayload('Rust', 7)),
        );
        renderIndex();
        await openMenu('Rust');
        await userEvent.click(screen.getByRole('menuitem', { name: 'Delete' }));
        const dialog = within(await screen.findByRole('alertdialog'));
        expect(await dialog.findByText('Entry 3')).toBeInTheDocument();
        expect(dialog.queryByText('Entry 4')).toBeNull();
        expect(dialog.getByText('and 3 more entries')).toBeInTheDocument();
        expect(
            dialog.getByRole('checkbox', { name: 'Also remove it from all 7 entries' }),
        ).toBeChecked();
        fireEvent.click(dialog.getByRole('button', { name: 'Delete term' }));
        await waitFor(() => expect(routerMock.reload).toHaveBeenCalled());
        expect(calls('POST')[0]).toMatchObject({
            url: '/cp/taxonomies/tags/bulk',
            body: {
                action: 'delete',
                slugs: ['rust'],
                site: 'default',
                force: true,
                removeLinks: true,
                expectedUsage: { rust: 7 },
            },
        });
        expect(screen.queryByRole('alertdialog')).toBeNull();
    });

    it('does not force an unused term, and asks again when it is used after all', async () => {
        const replies = [
            json(
                {
                    error: 'backlinks_exist',
                    message: '3 entries use this term.',
                    backlinks: [
                        {
                            entryId: 'e1',
                            title: 'Fresh entry',
                            collection: 'articles',
                            collectionTitle: 'Articles',
                            editUrl: '/x',
                            termSlugs: ['kubernetes'],
                        },
                    ],
                    usage: { kubernetes: 3 },
                },
                409,
            ),
            json(
                {
                    error: 'links_not_removable',
                    message: 'Fresh entry needs a tag.',
                    entryId: 'e1',
                    editUrl: '/cp/collections/articles/entries/e1',
                },
                422,
            ),
        ];
        fetchMock.mockImplementation(async (_url, init) =>
            init?.method === 'POST' ? replies.shift()! : json(termPayload('Kubernetes', 0)),
        );
        renderIndex();
        await openMenu('Kubernetes');
        await userEvent.click(screen.getByRole('menuitem', { name: 'Delete' }));
        const dialog = within(await screen.findByRole('alertdialog'));
        expect(await dialog.findByText(/No entries use it\./)).toBeInTheDocument();
        expect(dialog.queryByRole('checkbox')).toBeNull();
        const confirm = dialog.getByRole('button', { name: 'Delete term' });
        fireEvent.click(confirm);

        expect(await dialog.findByText('Fresh entry')).toBeInTheDocument();
        expect(calls('POST')[0].body).toMatchObject({
            force: false,
            removeLinks: false,
            expectedUsage: { kubernetes: 0 },
        });
        // The count includes two entries this user can't view.
        expect(dialog.getByText('and 2 more entries')).toBeInTheDocument();
        fireEvent.click(dialog.getByRole('checkbox', { name: 'Also remove it from all 3 entries' }));
        await waitFor(() => expect(confirm).toBeEnabled());
        fireEvent.click(confirm);
        expect(await dialog.findByText(/Fresh entry needs a tag\./)).toBeInTheDocument();
        expect(dialog.getByRole('link', { name: 'Open the entry' })).toHaveAttribute(
            'href',
            '/cp/collections/articles/entries/e1',
        );
        expect(calls('POST')[1].body).toMatchObject({
            force: true,
            removeLinks: false,
            expectedUsage: { kubernetes: 3 },
        });
        expect(routerMock.reload).not.toHaveBeenCalled();
    });

    it('can still delete when the user can view none of the entries', async () => {
        const replies = [
            json({ error: 'backlinks_exist', backlinks: [], usage: { kubernetes: 1 } }, 409),
            json({ ok: true }),
        ];
        fetchMock.mockImplementation(async (_url, init) =>
            init?.method === 'POST' ? replies.shift()! : json(termPayload('Kubernetes', 0)),
        );
        renderIndex();
        await openMenu('Kubernetes');
        await userEvent.click(screen.getByRole('menuitem', { name: 'Delete' }));
        await screen.findByText(/No entries use it\./);
        const confirm = screen.getByRole('button', { name: 'Delete term' });
        fireEvent.click(confirm);
        expect(await screen.findByText(/1 entry uses it\./)).toBeInTheDocument();
        await waitFor(() => expect(confirm).toBeEnabled());
        fireEvent.click(confirm);
        await waitFor(() => expect(routerMock.reload).toHaveBeenCalled());
        expect(calls('POST')[1].body).toMatchObject({
            force: true,
            removeLinks: true,
            expectedUsage: { kubernetes: 1 },
        });
    });

    it('links to the globals instead of offering a delete', async () => {
        fetchMock.mockImplementation(async (url) =>
            json({
                ...termPayload(String(url).includes('rust') ? 'Rust' : 'Kubernetes', 0),
                usedByGlobals: [
                    { ...SITE_GLOBAL, termSlugs: ['rust', 'kubernetes'] },
                    { ...SITE_GLOBAL, site: 'fr', editUrl: '/cp/globals/site?site=fr' },
                ],
            }),
        );
        renderIndex();
        fireEvent.click(screen.getByRole('checkbox', { name: 'Select all rows' }));
        fireEvent.click(
            within(screen.getByRole('region', { name: 'Bulk actions' })).getByRole('button', {
                name: 'Delete',
            }),
        );
        const dialog = within(
            await screen.findByRole('alertdialog', { name: 'Can’t delete these terms' }),
        );
        expect(dialog.getByText('2 globals use them. Remove them there first.')).toBeInTheDocument();
        expect(dialog.getByRole('link', { name: /Site settings \(default\)/ })).toHaveTextContent(
            'rust, kubernetes',
        );
        expect(dialog.getByRole('link', { name: /Site settings \(fr\)/ })).toHaveAttribute(
            'href',
            '/cp/globals/site?site=fr',
        );
        expect(dialog.queryByRole('button', { name: /Delete/ })).toBeNull();
        expect(dialog.getByRole('button', { name: /Close/ })).toBeInTheDocument();
    });

    it('names other terms and field defaults for what they are', async () => {
        const consoleError = vi.spyOn(console, 'error').mockImplementation(() => {});
        // The same handle everywhere: only kind and editUrl tell these apart.
        fetchMock.mockImplementation(async () =>
            json({
                ...termPayload('Kubernetes', 0),
                term: { ...termPayload('Kubernetes', 0).term, slugLocked: true },
                usedByGlobals: [
                    SITE_GLOBAL,
                    OTHER_TERM,
                    fieldDefault('Article'),
                    fieldDefault('Page'),
                ],
            }),
        );
        renderIndex();
        await openMenu('Kubernetes');
        await userEvent.click(screen.getByRole('menuitem', { name: 'Delete' }));
        const dialog = within(await screen.findByRole('alertdialog'));
        expect(
            await dialog.findByText(
                '1 global, 1 other term and 2 field defaults use it. Remove it there first.',
            ),
        ).toBeInTheDocument();
        expect(dialog.getAllByRole('link').map((link) => link.textContent)).toEqual([
            'Site settings',
            'K3s',
            'Main tag in Article',
            'Main tag in Page',
        ]);
        fireEvent.click(dialog.getByRole('button', { name: /Close/ }));
        await waitFor(() => expect(screen.queryByRole('alertdialog')).toBeNull());

        fireEvent.click(screen.getAllByRole('button', { name: 'Edit Kubernetes' })[0]);
        expect(
            await screen.findByText(
                /^Locked because 1 global, 1 other term and 2 field defaults use this tag\./,
            ),
        ).toBeInTheDocument();
        expect(
            screen.getByRole('heading', {
                name: 'Used by 1 global, 1 other term and 2 field defaults',
            }),
        ).toBeInTheDocument();
        expect(consoleError.mock.calls.flat().join(' ')).not.toMatch(/same key/);
        consoleError.mockRestore();
    });

    it('explains a global or a translation that the server finds', async () => {
        const replies = [
            json(
                {
                    error: 'term_inherited',
                    message: 'Bonjour gets this term from Hello.',
                    entryId: 'fr',
                    editUrl: '/cp/collections/articles/entries/fr',
                    originId: 'en',
                    originEditUrl: '/cp/collections/articles/entries/en',
                },
                422,
            ),
            json(
                {
                    error: 'term_in_global',
                    message: 'Site settings uses this term.',
                    globals: [SITE_GLOBAL],
                },
                409,
            ),
        ];
        fetchMock.mockImplementation(async (_url, init) =>
            init?.method === 'POST' ? replies.shift()! : json(termPayload('Rust', 2)),
        );
        renderIndex();
        await openMenu('Rust');
        await userEvent.click(screen.getByRole('menuitem', { name: 'Delete' }));
        const confirm = await screen.findByRole('button', { name: 'Delete term' });
        await waitFor(() => expect(confirm).toBeEnabled());
        fireEvent.click(confirm);
        expect(await screen.findByText(/Bonjour gets this term from Hello\./)).toBeInTheDocument();
        expect(screen.getByRole('link', { name: 'Open the original entry' })).toHaveAttribute(
            'href',
            '/cp/collections/articles/entries/en',
        );

        await waitFor(() => expect(confirm).toBeEnabled());
        fireEvent.click(confirm);
        expect(await screen.findByText('Site settings uses this term.')).toBeInTheDocument();
        expect(screen.getByRole('link', { name: 'Site settings' })).toHaveAttribute(
            'href',
            '/cp/globals/site',
        );
        expect(screen.queryByRole('button', { name: 'Delete term' })).toBeNull();
        expect(screen.queryByText(/Bonjour/)).toBeNull();
    });

    it('returns focus after cancelling', async () => {
        fetchMock.mockImplementation(async () => json(termPayload('Kubernetes', 0)));
        renderIndex();
        await openMenu('Kubernetes');
        await userEvent.click(screen.getByRole('menuitem', { name: 'Delete' }));
        await userEvent.click(await screen.findByRole('button', { name: /Cancel/ }));
        await waitFor(() =>
            expect(
                screen.getAllByRole('button', { name: 'Actions for Kubernetes' })[0],
            ).toHaveFocus(),
        );
    });

    it('counts every selected term again before deleting them together', async () => {
        // Kubernetes was unused when the table loaded and has an entry now.
        const kubernetes = termPayload('Kubernetes', 1);
        kubernetes.usedBy[0] = { ...kubernetes.usedBy[0], entryId: 'new', title: 'New use' };
        fetchMock.mockImplementation(async (url, init) =>
            init?.method === 'POST'
                ? json({ ok: true })
                : json(String(url).includes('kubernetes') ? kubernetes : termPayload('Rust', 2)),
        );
        renderIndex();
        fireEvent.click(screen.getByRole('checkbox', { name: 'Select all rows' }));
        const bar = within(screen.getByRole('region', { name: 'Bulk actions' }));
        expect(bar.getByText('2 selected')).toBeInTheDocument();
        fireEvent.click(bar.getByRole('button', { name: 'Delete' }));
        const dialog = within(await screen.findByRole('alertdialog'));
        expect(await dialog.findByText('New use')).toBeInTheDocument();
        expect(
            dialog.getByRole('checkbox', { name: 'Also remove them from all 3 entries' }),
        ).toBeChecked();
        fireEvent.click(dialog.getByRole('button', { name: 'Delete 2 terms' }));
        await waitFor(() =>
            expect(screen.queryByRole('region', { name: 'Bulk actions' })).toBeNull(),
        );
        expect(calls('POST')[0].body).toMatchObject({
            slugs: ['rust', 'kubernetes'],
            force: true,
            expectedUsage: { rust: 2, kubernetes: 1 },
        });
    });

    it('closes the term slideout after deleting from it', async () => {
        fetchMock.mockImplementation(async (_url, init) =>
            init?.method === 'POST' ? json({ ok: true }) : json(termPayload('Rust', 1)),
        );
        renderIndex();
        openRust();
        fireEvent.click(await screen.findByRole('button', { name: 'Delete tag…' }));
        const confirm = within(await screen.findByRole('alertdialog')).getByRole('button', {
            name: 'Delete term',
        });
        await waitFor(() => expect(confirm).toBeEnabled());
        fireEvent.click(confirm);
        await waitFor(() => expect(screen.queryByLabelText('Slug')).toBeNull());
    });
});

describe('Taxonomy settings', () => {
    const openSettings = () => {
        fireEvent.click(screen.getByRole('button', { name: 'Configure' }));
        return within(screen.getByRole('dialog', { name: /Configure taxonomy/ }));
    };

    it('saves title, route and collections', async () => {
        fetchMock
            .mockResolvedValueOnce(json({ errors: { route: ['Unknown token {year}.'] } }, 422))
            .mockResolvedValueOnce(json({ ok: true, message: 'Saved.' }));
        renderIndex();
        const dialog = openSettings();
        expect(dialog.getByLabelText('Handle')).toHaveAttribute('readonly');
        expect(dialog.getByLabelText('Route pattern')).toHaveAttribute(
            'placeholder',
            '/tags/{slug}',
        );
        expect(dialog.getByRole('button', { name: 'Delete' })).toBeDisabled();
        expect(dialog.getByText(/Unavailable while 2 entries use its terms/)).toBeInTheDocument();
        expect(dialog.getByRole('link', { name: 'Edit in Blueprint builder' })).toHaveAttribute(
            'href',
            '/cp/blueprints/taxonomies/tags/tag',
        );

        fireEvent.change(dialog.getByLabelText('Title'), { target: { value: '' } });
        fireEvent.click(dialog.getByRole('button', { name: 'Save' }));
        expect(await dialog.findByText('Title is required.')).toBeInTheDocument();
        expect(dialog.getByLabelText('Title')).toHaveAccessibleDescription('Title is required.');

        fireEvent.change(dialog.getByLabelText('Title'), { target: { value: 'Labels' } });
        fireEvent.change(dialog.getByLabelText('Route pattern'), {
            target: { value: '/{year}/{slug}' },
        });
        fireEvent.click(dialog.getByRole('checkbox', { name: 'Docs' }));
        expect(dialog.getByText('3 unsaved changes')).toBeInTheDocument();
        fireEvent.click(dialog.getByRole('button', { name: 'Save' }));
        expect(await dialog.findByText('Unknown token {year}.')).toBeInTheDocument();

        fireEvent.change(dialog.getByLabelText('Route pattern'), { target: { value: '' } });
        fireEvent.click(dialog.getByRole('button', { name: 'Save' }));
        await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
        expect(calls('PUT')[1]).toMatchObject({
            url: '/cp/taxonomies/tags',
            body: {
                title: 'Labels',
                route: null,
                collections: ['articles', 'docs'],
                etag: 'tax-etag',
            },
        });
        expect(routerMock.reload).toHaveBeenCalled();
    });

    it('leaves collection links alone without permission to change them', async () => {
        fetchMock.mockResolvedValue(json({ ok: true, indexUrl: '/cp/taxonomies/tags' }));
        const view = renderIndex({}, []);
        const dialog = openSettings();
        expect(dialog.queryByRole('checkbox')).toBeNull();
        expect(dialog.getByText(/permission to change which collections/)).toBeInTheDocument();
        fireEvent.change(dialog.getByLabelText('Title'), { target: { value: 'Labels' } });
        fireEvent.click(dialog.getByRole('button', { name: 'Save' }));
        await waitFor(() => expect(calls('PUT')).toHaveLength(1));
        expect(calls('PUT')[0].body).not.toHaveProperty('collections');
        view.unmount();

        renderList({ collectionOptions: [] });
        fireEvent.click(screen.getAllByRole('button', { name: 'New Taxonomy' })[0]);
        const create = within(screen.getByRole('dialog', { name: 'Create taxonomy' }));
        expect(create.queryByText('Used by')).toBeNull();
        fireEvent.change(create.getByLabelText('Title'), { target: { value: 'Topics' } });
        fireEvent.click(create.getByRole('button', { name: 'Create taxonomy' }));
        await waitFor(() => expect(calls('POST')).toHaveLength(1));
        expect(calls('POST')[0].body).not.toHaveProperty('collections');
    });

    it('reopens on the latest settings after a conflict', async () => {
        fetchMock.mockResolvedValueOnce(json({ error: 'etag_mismatch' }, 409));
        const view = renderIndex();
        const dialog = openSettings();
        fireEvent.change(dialog.getByLabelText('Title'), { target: { value: 'Mine' } });
        fireEvent.click(dialog.getByRole('button', { name: 'Save' }));
        fireEvent.click(await dialog.findByRole('button', { name: 'Load the latest version' }));
        await waitFor(() => expect(routerMock.reload).toHaveBeenCalled());
        view.rerender(indexElement({ title: 'Theirs', etag: 'tax-etag-2' }));
        expect(await screen.findByLabelText('Title')).toHaveValue('Theirs');
    });

    it('shows errors that have no field, and links the ones that do', async () => {
        fetchMock.mockImplementation(async () =>
            json(
                {
                    errors: {
                        handle: ['tags.yaml is not valid YAML.'],
                        collections: ['Docs is gone.'],
                    },
                },
                422,
            ),
        );
        renderIndex();
        const dialog = openSettings();
        fireEvent.click(dialog.getByRole('button', { name: 'Save' }));
        expect(await dialog.findByText('tags.yaml is not valid YAML.')).toBeInTheDocument();
        const docs = dialog.getByRole('checkbox', { name: 'Docs' });
        expect(docs).toBeInvalid();
        expect(docs).toHaveAccessibleDescription('Docs is gone.');
    });

    it('leaves the page after deleting with unsaved settings', async () => {
        fetchMock.mockResolvedValueOnce(json({ ok: true, message: 'Deleted.' }));
        renderIndex({ deletable: true, deleteBlockers: { entryCount: 0, fields: [], globals: [] } });
        const dialog = openSettings();
        fireEvent.change(dialog.getByLabelText('Title'), { target: { value: 'Labels' } });
        await waitFor(() => expect(beforeListeners.size).toBe(1));
        const deleteButton = dialog.getByRole('button', { name: 'Delete' });
        fireEvent.click(deleteButton);

        // ⌘S does nothing behind the confirmation, and cancelling returns focus.
        await screen.findByRole('alertdialog');
        await act(async () => {
            dispatchSaveShortcut();
        });
        expect(calls('PUT')).toHaveLength(0);
        fireEvent.click(
            within(screen.getByRole('alertdialog')).getByRole('button', { name: /Cancel/ }),
        );
        await waitFor(() => expect(deleteButton).toHaveFocus());

        fireEvent.click(deleteButton);
        fireEvent.click(await screen.findByRole('button', { name: 'Delete taxonomy' }));
        await waitFor(() => expect(completedVisits).toEqual(['/cp/taxonomies']));
    });

    it('deletes an unused taxonomy after confirming', async () => {
        fetchMock.mockResolvedValueOnce(json({ ok: true, message: 'Deleted.' }));
        renderIndex({
            deletable: true,
            deleteBlockers: { entryCount: 0, fields: [], globals: [] },
            blueprintUrl: null,
        });
        const dialog = openSettings();
        expect(dialog.getByRole('link', { name: 'Open Blueprint builder' })).toHaveAttribute(
            'href',
            '/cp/blueprints',
        );
        fireEvent.click(dialog.getByRole('button', { name: 'Delete' }));
        fireEvent.click(await screen.findByRole('button', { name: 'Delete taxonomy' }));
        await waitFor(() => expect(completedVisits).toEqual(['/cp/taxonomies']));
        expect(calls('DELETE')[0].url).toBe('/cp/taxonomies/tags');
    });

    it('says when only other terms or defaults block the delete', () => {
        renderIndex({
            deletable: false,
            deleteBlockers: {
                entryCount: 0,
                fields: [],
                globals: [OTHER_TERM, fieldDefault('Article')],
            },
        });
        expect(
            openSettings().getByText(
                'Unavailable while 1 other term and 1 field default use its terms (K3s, Main tag in Article). Remove the terms from there first.',
            ),
        ).toBeInTheDocument();
    });

    it('explains what blocks a delete the server refuses', async () => {
        fetchMock.mockResolvedValueOnce(
            json(
                {
                    error: 'taxonomy_in_use',
                    message: 'Tags is in use.',
                    deleteBlockers: {
                        entryCount: 1,
                        fields: [
                            { blueprintKey: 'collections/articles/article', fieldHandle: 'tags' },
                        ],
                        globals: [SITE_GLOBAL],
                    },
                },
                409,
            ),
        );
        renderIndex({ deletable: true, deleteBlockers: { entryCount: 0, fields: [], globals: [] } });
        const dialog = openSettings();
        fireEvent.click(dialog.getByRole('button', { name: 'Delete' }));
        fireEvent.click(await screen.findByRole('button', { name: 'Delete taxonomy' }));
        expect(
            await screen.findByText(
                'Unavailable while 1 entry uses its terms, 1 global uses its terms (Site settings) and a Blueprint field uses it (tags in collections/articles/article). Remove all three first.',
            ),
        ).toBeInTheDocument();
        expect(toastMock.error).toHaveBeenCalledWith('Tags is in use.');
        expect(routerMock.visit).not.toHaveBeenCalled();
    });
});

describe('collectionIcon', () => {
    it('prefers the Blueprint icon, then the handle, then structure', () => {
        const plain = collectionIcon('articles');
        expect(collectionIcon('articles', { blueprintIcon: 'mail' })).toBe(
            collectionIcon('newsletters'),
        );
        expect(collectionIcon('anything', { structured: true })).toBe(collectionIcon('pages'));
        for (const handle of ['docs', 'authors', 'changelog', 'home']) {
            expect(collectionIcon(handle)).not.toBe(plain);
        }
    });
});
