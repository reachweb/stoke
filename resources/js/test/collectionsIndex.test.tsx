import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { TooltipProvider } from '@/components/ui/tooltip';
import { StudioLayout } from '@/layouts/StudioLayout';
import CollectionsIndex, { type CollectionIndexRow } from '@/pages/Collections/Index';
import type { SharedNavCollection, SharedPageProps } from '@/types/inertia';

const mockVisit = vi.fn();
const mockPost = vi.fn();
const mockToastSuccess = vi.fn();
const mockToastError = vi.fn();
const mockValidatePrecognition = vi.fn();

const DEFAULT_NAV_COLLECTIONS: SharedNavCollection[] = [
    { handle: 'articles', title: 'Articles', entryCount: 42, routePattern: '/articles/{year}/{slug}' },
    { handle: 'pages', title: 'Pages', entryCount: 14, routePattern: '/{parent_uri}/{slug}' },
    { handle: 'authors', title: 'Authors', entryCount: 8, routePattern: null },
    { handle: 'changelog', title: 'Changelog', entryCount: 19, routePattern: '/changelog/{slug}' },
    { handle: 'docs', title: 'Docs', entryCount: 27, routePattern: '/docs/{parent_uri}/{slug}' },
    { handle: 'newsletters', title: 'Newsletters', entryCount: 0, routePattern: null },
];

let currentNavCollections: SharedNavCollection[] = DEFAULT_NAV_COLLECTIONS;

const SAMPLE_ROWS: CollectionIndexRow[] = [
    {
        handle: 'articles',
        title: 'Articles',
        sourcePath: 'collections/articles',
        route: '/articles/{year}/{slug}',
        dated: true,
        structured: false,
        blueprintHandle: 'article',
        blueprintKey: 'collections/articles/article',
        blueprintIcon: 'file-text',
        entryCount: 42,
        updatedLabel: '2h ago',
        indexUrl: '/cp/collections/articles',
        createUrl: '/cp/collections/articles/create',
        treeUrl: null,
        configureUrl: '/cp/blueprints/collections/articles/article',
        canCreateEntry: true,
        canConfigure: true,
    },
    {
        handle: 'pages',
        title: 'Pages',
        sourcePath: 'collections/pages',
        route: '/{parent_uri}/{slug}',
        dated: false,
        structured: true,
        blueprintHandle: 'page',
        blueprintKey: 'collections/pages/page',
        blueprintIcon: 'files',
        entryCount: 14,
        updatedLabel: '3d ago',
        indexUrl: '/cp/collections/pages',
        createUrl: '/cp/collections/pages/create',
        treeUrl: '/cp/collections/pages/tree',
        configureUrl: '/cp/blueprints/collections/pages/page',
        canCreateEntry: true,
        canConfigure: true,
    },
    {
        handle: 'authors',
        title: 'Authors',
        sourcePath: 'collections/authors',
        route: null,
        dated: false,
        structured: false,
        blueprintHandle: 'author',
        blueprintKey: 'collections/authors/author',
        blueprintIcon: 'users',
        entryCount: 8,
        updatedLabel: '2w ago',
        indexUrl: '/cp/collections/authors',
        createUrl: '/cp/collections/authors/create',
        treeUrl: null,
        configureUrl: '/cp/blueprints/collections/authors/author',
        canCreateEntry: true,
        canConfigure: true,
    },
    {
        handle: 'newsletters',
        title: 'Newsletters',
        sourcePath: 'collections/newsletters',
        route: null,
        dated: true,
        structured: false,
        blueprintHandle: 'newsletter',
        blueprintKey: 'collections/newsletters/newsletter',
        blueprintIcon: 'mail',
        entryCount: 0,
        updatedLabel: '3w ago',
        indexUrl: '/cp/collections/newsletters',
        createUrl: '/cp/collections/newsletters/create',
        treeUrl: null,
        configureUrl: '/cp/blueprints/collections/newsletters/newsletter',
        canCreateEntry: true,
        canConfigure: true,
    },
];

function buildSharedProps(): SharedPageProps {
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
            collections: currentNavCollections,
            taxonomies: [{ handle: 'tags', title: 'Tags', termCount: 14 }],
            globals: [{ handle: 'site', title: 'Site settings' }],
            navigationsCount: 2,
            assetsCount: 218,
            git: { enabled: true, branch: 'main', ahead: 2, syncedLabel: 'synced 2m ago' },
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
}

vi.mock('sonner', () => ({
    toast: Object.assign(vi.fn(), {
        success: (...args: unknown[]) => mockToastSuccess(...args),
        error: (...args: unknown[]) => mockToastError(...args),
        warning: vi.fn(),
    }),
}));

vi.mock('@inertiajs/react', () => ({
    Head: ({ title }: { title?: string }) => <title>{title}</title>,
    Link: ({
        href,
        children,
        ...rest
    }: {
        href: string;
        children: React.ReactNode;
        [key: string]: unknown;
    }) => (
        <a href={href} {...rest}>
            {children}
        </a>
    ),
    usePage: () => ({ props: buildSharedProps(), flash: {} }),
    router: {
        visit: (...args: unknown[]) => mockVisit(...args),
        post: (...args: unknown[]) => mockPost(...args),
    },
}));

vi.mock('@/lib/precognition', () => ({
    precognitiveValidate: (...args: unknown[]) => mockValidatePrecognition(...args),
}));

describe('Collections Index & StudioLayout Collections Submenu', () => {
    beforeEach(() => {
        window.localStorage.clear();
        currentNavCollections = DEFAULT_NAV_COLLECTIONS;
        mockVisit.mockReset();
        mockPost.mockReset();
        mockToastSuccess.mockReset();
        mockToastError.mockReset();
        mockValidatePrecognition.mockReset();
        mockValidatePrecognition.mockResolvedValue({ ok: true, status: 204, errors: {} });
    });

    afterEach(() => {
        vi.restoreAllMocks();
    });

    it('renders Collections index table, filters by mode/search, and highlights parent row in rail', () => {
        render(
            <TooltipProvider>
                <CollectionsIndex
                    collections={SAMPLE_ROWS}
                    totalCount={SAMPLE_ROWS.length}
                    canCreate
                    createUrl="/cp/collections"
                />
            </TooltipProvider>,
        );

        expect(screen.getByRole('heading', { name: 'Collections' })).toBeInTheDocument();
        expect(screen.getByText('4 collections')).toBeInTheDocument();

        // Rail: Collections parent row is active (`aria-current="page"`) and submenu is expanded.
        const nav = screen.getByRole('navigation', { name: 'Primary studio navigation' });
        const parentLink = within(nav).getByRole('link', { name: /Collections/i });
        expect(parentLink).toHaveAttribute('href', '/cp/collections');
        expect(parentLink).toHaveAttribute('aria-current', 'page');

        const toggleBtn = within(nav).getByRole('button', { name: 'Collapse Collections' });
        expect(toggleBtn).toHaveAttribute('aria-expanded', 'true');
        expect(within(nav).getByRole('link', { name: /Articles\s*42/ })).toHaveAttribute(
            'href',
            '/cp/collections/articles',
        );

        // Collapsing hides the submenu and updates aria-expanded.
        fireEvent.click(toggleBtn);
        expect(within(nav).getByRole('button', { name: 'Expand Collections' })).toHaveAttribute(
            'aria-expanded',
            'false',
        );
        expect(within(nav).queryByRole('link', { name: /Articles\s*42/ })).not.toBeInTheDocument();

        // Table shows route pills, "No public route", tree action, and configure action.
        const table = screen.getByRole('table');
        expect(within(table).getByText('/articles/{year}/{slug}')).toBeInTheDocument();
        expect(within(table).getAllByText('No public route').length).toBeGreaterThanOrEqual(2);
        expect(within(table).getByRole('link', { name: 'Open Pages tree' })).toHaveAttribute(
            'href',
            '/cp/collections/pages/tree',
        );
        expect(within(table).getByRole('link', { name: 'Configure Articles' })).toHaveAttribute(
            'href',
            '/cp/blueprints/collections/articles/article',
        );

        // Segmented filter: Structured -> only Pages remains in table.
        fireEvent.click(screen.getByRole('button', { name: 'Structured' }));
        expect(within(screen.getByRole('table')).getByText('Pages')).toBeInTheDocument();
        expect(within(screen.getByRole('table')).queryByText('Articles')).not.toBeInTheDocument();

        // Unrouted filter -> Authors and Newsletters.
        fireEvent.click(screen.getByRole('button', { name: 'Unrouted' }));
        expect(within(screen.getByRole('table')).getByText('Authors')).toBeInTheDocument();
        expect(within(screen.getByRole('table')).getByText('Newsletters')).toBeInTheDocument();
        expect(within(screen.getByRole('table')).queryByText('Pages')).not.toBeInTheDocument();

        // Search with no match renders empty filter message and Clear filters resets.
        const searchInput = screen.getByRole('searchbox', { name: 'Filter collections' });
        fireEvent.change(searchInput, { target: { value: 'does-not-exist' } });
        expect(screen.getByText('No collections match the current filter.')).toBeInTheDocument();
        fireEvent.click(screen.getByRole('button', { name: 'Clear filters' }));
        expect(within(screen.getByRole('table')).getByText('Articles')).toBeInTheDocument();

        // Mobile drawer on `/cp/collections`: only "All collections" has `aria-current="page"`
        // while expanded, and collapsing falls back to marking the parent "Collections" link.
        fireEvent.click(screen.getByRole('button', { name: 'Open navigation menu' }));
        const drawer = screen.getByRole('dialog');
        // Ensure expanded inside mobile drawer (earlier test step collapsed desktop state).
        const mobileExpand = within(drawer).queryByRole('button', { name: 'Expand Collections' });
        if (mobileExpand) {
            fireEvent.click(mobileExpand);
        }
        const mobileParentLink = within(drawer).getByRole('link', { name: /^Collections/ });
        const mobileAllLink = within(drawer).getByRole('link', { name: 'All collections' });
        expect(mobileAllLink).toHaveAttribute('aria-current', 'page');
        expect(mobileParentLink).not.toHaveAttribute('aria-current');

        fireEvent.click(within(drawer).getByRole('button', { name: 'Collapse Collections' }));
        expect(within(drawer).queryByRole('link', { name: 'All collections' })).not.toBeInTheDocument();
        expect(within(drawer).getByRole('link', { name: /^Collections/ })).toHaveAttribute(
            'aria-current',
            'page',
        );
    });

    it('honors deep-linked initial filters and lets users reset back to All', () => {
        render(
            <TooltipProvider>
                <CollectionsIndex
                    collections={SAMPLE_ROWS}
                    totalCount={SAMPLE_ROWS.length}
                    filters={{ mode: 'dated', q: '' }}
                    canCreate
                    createUrl="/cp/collections"
                />
            </TooltipProvider>,
        );

        expect(within(screen.getByRole('table')).getByText('Articles')).toBeInTheDocument();
        expect(within(screen.getByRole('table')).queryByText('Pages')).not.toBeInTheDocument();

        fireEvent.click(screen.getByRole('button', { name: 'All' }));
        expect(within(screen.getByRole('table')).getByText('Pages')).toBeInTheDocument();
        expect(within(screen.getByRole('table')).getByText('Authors')).toBeInTheDocument();
    });

    it('renders active child row in expanded rail, collapsed rail flyout, and mobile drawer', () => {
        const { unmount } = render(
            <TooltipProvider>
                <StudioLayout
                    activeSection="collections"
                    activeCollectionHandle="articles"
                    breadcrumbs={[
                        { label: 'Collections', href: '/cp/collections' },
                        { label: 'Articles' },
                    ]}
                >
                    <div>Articles view</div>
                </StudioLayout>
            </TooltipProvider>,
        );

        const nav = screen.getByRole('navigation', { name: 'Primary studio navigation' });
        const parentLink = within(nav).getByRole('link', { name: /Collections/i });
        const articlesChild = within(nav).getByRole('link', { name: /Articles\s*42/ });
        expect(parentLink).not.toHaveAttribute('aria-current');
        expect(articlesChild).toHaveAttribute('aria-current', 'page');

        // Open mobile navigation drawer -> shows expanded Collections with "All collections" + active child.
        fireEvent.click(screen.getByRole('button', { name: 'Open navigation menu' }));
        const drawer = screen.getByRole('dialog');
        expect(within(drawer).getByRole('link', { name: 'All collections' })).toHaveAttribute(
            'href',
            '/cp/collections',
        );
        expect(within(drawer).getByRole('link', { name: /Articles\s*42/ })).toHaveAttribute(
            'aria-current',
            'page',
        );
        unmount();

        // Collapsed 56px rail opens the Collections Popover flyout (`frame:eig8ud8d67`).
        render(
            <TooltipProvider>
                <StudioLayout
                    activeSection="collections"
                    activeCollectionHandle="articles"
                    collapseRail
                    breadcrumbs={[{ label: 'Articles' }]}
                >
                    <div>Focus editor</div>
                </StudioLayout>
            </TooltipProvider>,
        );

        const collapsedTrigger = screen.getByRole('button', { name: 'Collections' });
        fireEvent.click(collapsedTrigger);
        expect(screen.getByRole('link', { name: /All collections\s*6/ })).toHaveAttribute(
            'href',
            '/cp/collections',
        );
        expect(screen.getByRole('link', { name: /Articles\s*42/ })).toHaveAttribute(
            'aria-current',
            'page',
        );
    });

    it('renders empty state with 0 collections and no rail chevron or header button', () => {
        currentNavCollections = [];

        render(
            <TooltipProvider>
                <CollectionsIndex
                    collections={[]}
                    totalCount={0}
                    canCreate
                    createUrl="/cp/collections"
                />
            </TooltipProvider>,
        );

        expect(screen.getByText('0 collections')).toBeInTheDocument();
        expect(screen.getByRole('heading', { name: 'No collections yet.' })).toBeInTheDocument();
        expect(screen.getByText('create_collection')).toBeInTheDocument();
        expect(screen.queryByRole('searchbox', { name: 'Filter collections' })).not.toBeInTheDocument();
        // Only the centered empty-state "+ New Collection" button exists.
        expect(screen.getAllByRole('button', { name: /New Collection/i })).toHaveLength(1);

        // Rail has no chevron or submenu when count is 0.
        const nav = screen.getByRole('navigation', { name: 'Primary studio navigation' });
        expect(within(nav).queryByRole('button', { name: /Collections/i })).not.toBeInTheDocument();
        expect(within(nav).getByRole('link', { name: /Collections\s*0/ })).toHaveAttribute(
            'aria-current',
            'page',
        );
    });

    it('auto-generates handle and route in Create collection dialog, validates via Precognition, and submits', async () => {
        const fetchMock = vi.fn().mockResolvedValue({
            ok: true,
            status: 201,
            headers: new Headers(),
            json: async () => ({
                ok: true,
                handle: 'podcasts',
                indexUrl: '/cp/collections/podcasts',
                message: 'Created collection "Podcasts".',
            }),
        });
        vi.stubGlobal('fetch', fetchMock);

        render(
            <TooltipProvider>
                <CollectionsIndex
                    collections={SAMPLE_ROWS}
                    totalCount={SAMPLE_ROWS.length}
                    canCreate
                    createUrl="/cp/collections"
                />
            </TooltipProvider>,
        );

        fireEvent.click(
            within(screen.getByRole('main')).getByRole('button', { name: 'New Collection' }),
        );
        const dialog = screen.getByRole('dialog', { name: 'Create collection' });

        const titleInput = within(dialog).getByLabelText('Title');
        const handleInput = within(dialog).getByLabelText('Handle');
        const routeInput = within(dialog).getByLabelText('Route pattern');

        fireEvent.change(titleInput, { target: { value: 'Podcasts' } });
        expect(handleInput).toHaveValue('podcasts');
        expect(routeInput).toHaveValue('/podcasts/{slug}');

        // Blur triggers Precognition on handle.
        mockValidatePrecognition.mockResolvedValueOnce({
            ok: false,
            status: 422,
            errors: { handle: "Collection 'podcasts' already exists." },
        });
        fireEvent.blur(handleInput);
        expect(
            await within(dialog).findByText("Collection 'podcasts' already exists."),
        ).toBeInTheDocument();

        // Toggle switches and submit valid payload.
        fireEvent.click(within(dialog).getByRole('switch', { name: 'Dated entries' }));
        fireEvent.click(within(dialog).getByRole('button', { name: 'Create collection' }));

        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledWith(
                '/cp/collections',
                expect.objectContaining({
                    method: 'POST',
                    body: JSON.stringify({
                        title: 'Podcasts',
                        handle: 'podcasts',
                        route: '/podcasts/{slug}',
                        dated: true,
                        structured: false,
                    }),
                }),
            );
        });

        await waitFor(() => {
            expect(mockToastSuccess).toHaveBeenCalledWith('Created collection "Podcasts".');
            expect(mockVisit).toHaveBeenCalledWith('/cp/collections/podcasts');
        });
    });
});
