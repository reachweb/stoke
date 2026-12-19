import * as React from 'react';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { ReplicatorBuilder } from '@/components/editor/ReplicatorBuilder';
import { TreeBuilder } from '@/components/editor/TreeBuilder';
import { TooltipProvider } from '@/components/ui/tooltip';
import {
    applyTreeDrop,
    buildTree,
    computeProjectedUri,
    flattenTree,
    getProjection,
    getSubtreeHeight,
    indentTreeItem,
    moveTreeItemDown,
    moveTreeItemUp,
    outdentTreeItem,
    removeChildrenOf,
    type TreeItemNode,
} from '@/lib/treeDnd';
import EntriesTree from '@/pages/Entries/Tree';
import NavigationsEdit from '@/pages/Navigations/Edit';
import type {
    CollectionTreePayload,
    NavigationEditPayload,
    ReplicatorBlockValue,
    ResolvedBlockDef,
    ResolvedFieldDef,
} from '@/types/blueprint';
import type { SharedPageProps } from '@/types/inertia';

const mockVisit = vi.fn();
const mockPut = vi.fn();
const mockToastError = vi.fn();
const mockToastSuccess = vi.fn();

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
        collections: [{ handle: 'pages', title: 'Pages', entryCount: 4 }],
        taxonomies: [],
        globals: [],
        navigationsCount: 1,
        assetsCount: 0,
        git: { enabled: true, branch: 'main', ahead: 0, syncedLabel: 'synced' },
    },
    sites: [
        {
            handle: 'default',
            name: 'Fieldnotes Journal',
            locale: 'en',
            urlPrefix: '/',
            domain: 'fieldnotes.dev',
            monogram: 'FJ',
            isDefault: true,
        },
    ],
    activeSite: {
        handle: 'default',
        name: 'Fieldnotes Journal',
        locale: 'en',
        urlPrefix: '/',
        domain: 'fieldnotes.dev',
        monogram: 'FJ',
        isDefault: true,
    },
    flash: {},
    aiPendingCount: 0,
    errors: {},
};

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
    usePage: () => ({ props: sharedProps, flash: {} }),
    router: {
        visit: (...args: unknown[]) => mockVisit(...args),
        put: (...args: unknown[]) => mockPut(...args),
        post: vi.fn(),
        delete: vi.fn(),
        reload: vi.fn(),
        on: () => () => {},
    },
}));

// ============================================================================
// 1. ReplicatorBuilder (`T4.9`, `frame:xlnvbstl6m`)
// ============================================================================

const heroBlock: ResolvedBlockDef = {
    handle: 'hero',
    title: 'Hero',
    description: 'Full-width hero banner',
    icon: 'layout',
    fields: [
        {
            handle: 'heading',
            display: 'Heading',
            type: 'text',
            required: true,
            localizable: true,
            width: 100,
            isMultiple: false,
            defaultValue: 'Build Fast',
            validate: [],
            config: {},
        },
        {
            handle: 'cta_url',
            display: 'CTA URL',
            type: 'text',
            required: false,
            localizable: false,
            width: 100,
            isMultiple: false,
            validate: [],
            config: {},
        },
    ],
};

const ctaBlock: ResolvedBlockDef = {
    handle: 'cta',
    title: 'CTA Banner',
    description: 'Call to action footer strip',
    icon: 'megaphone',
    fields: [
        {
            handle: 'label',
            display: 'Button label',
            type: 'text',
            required: true,
            localizable: true,
            width: 100,
            isMultiple: false,
            defaultValue: 'Get started',
            validate: [],
            config: {},
        },
    ],
};

const replicatorFieldDef: ResolvedFieldDef = {
    handle: 'blocks',
    display: 'Page Blocks',
    type: 'replicator',
    required: false,
    localizable: true,
    width: 100,
    isMultiple: true,
    validate: [],
    config: { blocks: ['hero', 'cta'] },
    blocks: [heroBlock, ctaBlock],
};

describe('T4.9 ReplicatorBuilder', () => {
    it('adds blocks in flattened wire shape, duplicates with fresh ULID, toggles enabled, collapses, and auto-expands on error', async () => {
        const latest: { current: ReplicatorBlockValue[] } = { current: [] };

        function Harness({ errors = {} }: { errors?: Record<string, string> }) {
            const [blocks, setBlocks] = React.useState<ReplicatorBlockValue[]>([
                {
                    id: '01JBLK00000000000000000001',
                    type: 'hero',
                    enabled: true,
                    heading: 'Welcome',
                    cta_url: '/docs',
                },
            ]);

            return (
                <TooltipProvider>
                    <ReplicatorBuilder
                        id="field-blocks"
                        name="data.blocks"
                        label="Page Blocks"
                        handle="blocks"
                        value={blocks}
                        onChange={(next) => {
                            latest.current = next;
                            setBlocks(next);
                        }}
                        allowedBlocks={replicatorFieldDef.blocks ?? []}
                        rootData={{}}
                        context={{
                            site: 'default',
                            colorPresets: [],
                            entriesByRef: {}, termsByRef: {},
                        }}
                        getErrorAtPath={(path) => errors[path]}
                    />
                </TooltipProvider>
            );
        }

        const { rerender } = render(<Harness />);

        // Add a CTA block via between-block "+ Add block" button after Hero.
        const addButtons = screen.getAllByRole('button', { name: /add block/i });
        fireEvent.click(addButtons[0]);

        const ctaOption = await waitFor(() => screen.getByRole('option', { name: /cta banner/i }));
        fireEvent.click(ctaOption);

        await waitFor(() => {
            expect(latest.current).toHaveLength(2);
        });
        // CRITICAL: Wire shape MUST be flattened `{ id, type, enabled, label }` — NOT nested `.values`!
        expect(latest.current[1].type).toBe('cta');
        expect(latest.current[1].enabled).toBe(true);
        expect(latest.current[1].label).toBe('Get started');
        expect('values' in latest.current[1]).toBe(false);

        // Duplicate block 0 via header Duplicate button -> fresh unique ULID!
        fireEvent.click(screen.getByRole('button', { name: /duplicate hero/i }));

        await waitFor(() => {
            expect(latest.current).toHaveLength(3);
        });
        expect(latest.current[1].type).toBe('hero');
        expect(latest.current[1].heading).toBe('Welcome');
        expect(latest.current[1].id).not.toBe(latest.current[0].id);

        // Disable first Hero block via switch.
        const toggleSwitches = screen.getAllByRole('switch', { name: /hero enabled/i });
        fireEvent.click(toggleSwitches[0]);
        await waitFor(() => {
            expect(latest.current[0].enabled).toBe(false);
        });

        // Collapse all blocks.
        fireEvent.click(screen.getByRole('button', { name: /collapse all/i }));
        expect(screen.queryByDisplayValue('Welcome')).not.toBeInTheDocument();

        // Inject nested validation error at `data.blocks.0.heading` -> auto-expands block 0!
        rerender(<Harness errors={{ 'data.blocks.0.heading': 'Heading is required.' }} />);
        await waitFor(() => {
            expect(screen.getByText('Heading is required.')).toBeInTheDocument();
        });
        expect(screen.getByDisplayValue('Welcome')).toBeInTheDocument();
    });
});

// ============================================================================
// 2. Pure `treeDnd.ts` Projection, Cycle, Subtree-Height Clamping & Reducers
// ============================================================================

describe('T4.9 treeDnd pure utilities', () => {
    const sampleTree: TreeItemNode<null>[] = [
        { id: 'home', label: 'Home', collapsed: false, meta: null, children: [] },
        {
            id: 'docs',
            label: 'Docs',
            collapsed: false,
            meta: null,
            children: [
                {
                    id: 'guides',
                    label: 'Guides',
                    collapsed: false,
                    meta: null,
                    children: [
                        { id: 'routing', label: 'Routing', collapsed: false, meta: null, children: [] },
                    ],
                },
                { id: 'api', label: 'API', collapsed: false, meta: null, children: [] },
            ],
        },
        { id: 'about', label: 'About', collapsed: false, meta: null, children: [] },
    ];

    it('flattens tree, computes subtree height, and strips descendants of active parent (cycle guard)', () => {
        const flat = flattenTree(sampleTree);
        expect(flat.map((i) => [i.id, i.depth, i.parentId])).toEqual([
            ['home', 0, null],
            ['docs', 0, null],
            ['guides', 1, 'docs'],
            ['routing', 2, 'guides'],
            ['api', 1, 'docs'],
            ['about', 0, null],
        ]);

        expect(getSubtreeHeight(sampleTree[0])).toBe(0);
        expect(getSubtreeHeight(sampleTree[1])).toBe(2);
        expect(getSubtreeHeight(sampleTree[1].children[0])).toBe(1);

        // Removing children of 'docs' prevents dropping 'docs' inside 'guides', 'routing', or 'api'.
        const withoutDocsChildren = removeChildrenOf(flat, ['docs']);
        expect(withoutDocsChildren.map((i) => i.id)).toEqual(['home', 'docs', 'about']);

        // Round-trip rebuild matches original tree structure.
        const rebuilt = buildTree(flat);
        expect(rebuilt.map((n) => n.id)).toEqual(['home', 'docs', 'about']);
        expect(rebuilt[1].children.map((n) => n.id)).toEqual(['guides', 'api']);
        expect(rebuilt[1].children[0].children.map((n) => n.id)).toEqual(['routing']);
    });

    it('projects horizontal nesting/outdenting, clamps by subtree height, and aborts when minDepth > maxDepth', () => {
        const flat = flattenTree(sampleTree);

        // Dragging leaf 'about' right by +28px under 'api' (depth 1) nests it at depth 2 under 'api'.
        const nestProj = getProjection(flat, 'about', 'about', 28, 28, 4);
        expect(nestProj.dropAllowed).toBe(true);
        expect(nestProj.depth).toBe(1);
        expect(nestProj.parentId).toBe('docs');

        // Subtree-height clamping: drag 'guides' (height = 1, has child 'routing') into maxDepth = 2.
        // Max allowed depth for 'guides' is maxDepth - 1 - height = 2 - 1 - 1 = 0!
        const flatWithoutGuidesChildren = removeChildrenOf(flat, ['guides']);
        const clamped = getProjection(
            flatWithoutGuidesChildren,
            'guides',
            'about',
            56, // tries to indent deep
            28,
            2,
        );
        expect(clamped.dropAllowed).toBe(true);
        expect(clamped.depth).toBe(0);
        expect(clamped.depthClamped).toBe(true);

        // Drop-abort guard (`minDepth > maxDepth`):
        // Drag a 2-level subtree (`guides` -> `routing`, height = 1) into a `maxDepth = 2` tree
        // right BEFORE `api` (which sits at depth 1). Because next sibling `api` has depth 1,
        // `minDepth = 1`, while `maxAllowedDepth = 2 - 1 - 1 = 0` -> `minDepth > maxDepth` -> ABORT!
        const twoLevelTree: TreeItemNode<null>[] = [
            {
                id: 'docs',
                label: 'Docs',
                collapsed: false,
                meta: null,
                children: [
                    { id: 'intro', label: 'Intro', collapsed: false, meta: null, children: [] },
                    { id: 'api', label: 'API', collapsed: false, meta: null, children: [] },
                ],
            },
            {
                id: 'guides',
                label: 'Guides',
                collapsed: false,
                meta: null,
                children: [
                    { id: 'routing', label: 'Routing', collapsed: false, meta: null, children: [] },
                ],
            },
        ];
        const twoFlat = removeChildrenOf(flattenTree(twoLevelTree), ['guides']);
        const abortProj = getProjection(twoFlat, 'guides', 'intro', 28, 28, 2);
        expect(abortProj.dropAllowed).toBe(false);
        expect(abortProj.depthClamped).toBe(true);

        // applyTreeDrop must abort and leave tree unchanged when dropAllowed is false!
        const dropRes = applyTreeDrop(twoLevelTree, 'guides', 'intro', abortProj);
        expect(dropRes).toEqual(twoLevelTree);
    });

    it('preserves collapsed descendants when moving a collapsed parent node', () => {
        const collapsedTree: TreeItemNode<null>[] = [
            { id: 'home', label: 'Home', collapsed: false, meta: null, children: [] },
            {
                id: 'docs',
                label: 'Docs',
                collapsed: true,
                meta: null,
                children: [
                    { id: 'secret', label: 'Hidden Child', collapsed: false, meta: null, children: [] },
                ],
            },
        ];

        const flat = removeChildrenOf(flattenTree(collapsedTree), ['docs']);
        const proj = getProjection(flat, 'docs', 'home', 0, 28, 3);
        expect(proj.dropAllowed).toBe(true);
        const moved = applyTreeDrop(collapsedTree, 'docs', 'home', proj);
        expect(moved[0].id).toBe('docs');
        expect(moved[0].children).toHaveLength(1);
        expect(moved[0].children[0].id).toBe('secret');
    });

    it('supports keyboard reducers (move up/down, indent with maxDepth guard, outdent) and URI projection', () => {
        const movedUp = moveTreeItemUp(sampleTree, 'about');
        expect(movedUp.moved).toBe(true);
        expect(movedUp.tree.map((n) => n.id)).toEqual(['home', 'about', 'docs']);

        const movedDown = moveTreeItemDown(movedUp.tree, 'about');
        expect(movedDown.moved).toBe(true);
        expect(movedDown.tree.map((n) => n.id)).toEqual(['home', 'docs', 'about']);

        // Indent 'about' under 'docs' succeeds at maxDepth = 3.
        const indented = indentTreeItem(sampleTree, 'about', 3);
        expect(indented.moved).toBe(true);
        expect(indented.tree[1].children.map((n) => n.id)).toEqual(['guides', 'api', 'about']);

        // Refuses indenting 'docs' (subtreeHeight = 2) under 'home' when maxDepth = 3 (depth 1 + 2 = 3 >= maxDepth).
        const refused = indentTreeItem(sampleTree, 'docs', 3);
        expect(refused.moved).toBe(false);

        // Outdent 'api' moves it to root after 'docs'.
        const outdented = outdentTreeItem(sampleTree, 'api');
        expect(outdented.moved).toBe(true);
        expect(outdented.tree.map((n) => n.id)).toEqual(['home', 'docs', 'api', 'about']);

        expect(computeProjectedUri('/{parent_uri}/{slug}', '', 'about')).toBe('/about');
        expect(computeProjectedUri('/{parent_uri}/{slug}', 'about/team', 'press')).toBe(
            '/about/team/press',
        );
        expect(computeProjectedUri('/kb/{parent_uri}/{slug}', 'guides', 'routing')).toBe(
            '/kb/guides/routing',
        );
    });
});

// ============================================================================
// 3. TreeBuilder WAI-ARIA + Keyboard Shortcuts & Page Screens
// ============================================================================

describe('T4.9 TreeBuilder, Navigations/Edit, and Entries/Tree', () => {
    beforeEach(() => {
        mockVisit.mockClear();
        mockPut.mockClear();
        mockToastError.mockClear();
        mockToastSuccess.mockClear();
    });

    it('renders WAI-ARIA role=tree/treeitem and mutates hierarchy via Alt+Arrow shortcuts with aria-live', async () => {
        function TreeHarness() {
            const [items, setItems] = React.useState<TreeItemNode<null>[]>([
                { id: 'a', label: 'Alpha', collapsed: false, meta: null, children: [] },
                { id: 'b', label: 'Beta', collapsed: false, meta: null, children: [] },
            ]);
            return (
                <TreeBuilder
                    items={items}
                    onChange={setItems}
                    maxDepth={3}
                    ariaLabel="Test hierarchy"
                    renderRowContent={(item) => <span>{item.node.label}</span>}
                    renderDragOverlay={(node) => <span>{node.label}</span>}
                />
            );
        }

        render(<TreeHarness />);

        const treeEl = screen.getByRole('tree', { name: 'Test hierarchy' });
        expect(treeEl).toBeInTheDocument();
        const betaItem = screen.getByRole('treeitem', { name: 'Beta' });
        expect(betaItem).toHaveAttribute('aria-level', '1');

        // Alt+ArrowRight indents Beta inside Alpha (aria-level becomes 2).
        fireEvent.keyDown(betaItem, { key: 'ArrowRight', altKey: true });
        await waitFor(() => {
            expect(screen.getByRole('treeitem', { name: 'Beta' })).toHaveAttribute(
                'aria-level',
                '2',
            );
        });
        await waitFor(() => {
            expect(screen.getByTestId('tree-live-region')).toHaveTextContent(
                /nested beta inside alpha/i,
            );
        });

        // Alt+ArrowLeft outdents Beta back to root (aria-level becomes 1).
        fireEvent.keyDown(screen.getByRole('treeitem', { name: 'Beta' }), {
            key: 'ArrowLeft',
            altKey: true,
        });
        await waitFor(() => {
            expect(screen.getByRole('treeitem', { name: 'Beta' })).toHaveAttribute(
                'aria-level',
                '1',
            );
        });
    });

    it('renders Navigations/Edit, adds a navigation item, edits inspector, and submits via router.put', async () => {
        const payload: NavigationEditPayload = {
            navigation: {
                handle: 'main',
                title: 'Main Navigation',
                site: 'default',
                maxDepth: 3,
                sourcePath: 'content/trees/navigations/default/main.yaml',
                fileName: 'main.yaml',
                etag: 'etag-123',
                itemCount: 2,
                saveUrl: '/cp/navigations/main',
            },
            tree: [
                {
                    id: 'nav_home',
                    title: 'Home',
                    entryId: 'entry_home',
                    resolvedPath: '/',
                    isExternal: false,
                    visible: true,
                    data: {},
                    children: [],
                },
                {
                    id: 'nav_docs',
                    title: 'Docs',
                    url: '/docs',
                    resolvedPath: '/docs',
                    isExternal: false,
                    visible: true,
                    data: {},
                    children: [],
                },
            ],
            hydratedEntries: {},
            navigations: [
                { handle: 'main', title: 'Main Navigation', itemCount: 2, editUrl: '/cp/navigations/main' },
            ],
            canEdit: true,
        };

        render(
            <TooltipProvider>
                <NavigationsEdit {...payload} />
            </TooltipProvider>,
        );

        expect(screen.getByRole('heading', { name: 'Main Navigation' })).toBeInTheDocument();
        expect(screen.getByText('main.yaml')).toBeInTheDocument();

        // Add a new item via "+ Add Item" button.
        fireEvent.click(screen.getByRole('button', { name: /add item/i }));
        const labelInput = await waitFor(() => screen.getByDisplayValue('New Link'));

        // Rename item in the right inspector panel.
        fireEvent.change(labelInput, { target: { value: 'Changelog' } });

        // Save Navigation triggers router.put('/cp/navigations/main', ...).
        const saveBtn = screen.getByRole('button', { name: /save navigation/i });
        expect(saveBtn).not.toBeDisabled();
        fireEvent.click(saveBtn);

        await waitFor(() => {
            expect(mockPut).toHaveBeenCalledTimes(1);
        });
        expect(mockPut.mock.calls[0][0]).toBe('/cp/navigations/main');
        const sentBody = mockPut.mock.calls[0][1] as {
            expectedEtag?: string;
            tree: Array<{ title: string }>;
        };
        expect(sentBody.expectedEtag).toBe('etag-123');
        expect(sentBody.tree.map((i) => i.title)).toEqual(['Home', 'Docs', 'Changelog']);
    });

    it('renders Entries/Tree structured page hierarchy, updates live URIs on keyboard indent, and saves tree', async () => {
        const treePayload: CollectionTreePayload = {
            collection: {
                handle: 'pages',
                title: 'Pages',
                singularTitle: 'Page',
                route: '/{parent_uri}/{slug}',
                dated: false,
                structured: true,
                sortDir: 'asc',
                contentDir: 'content/collections/pages/',
                createUrl: '/cp/collections/pages/create',
                indexUrl: '/cp/collections/pages',
                bulkUrl: '/cp/collections/pages/bulk',
                treeUrl: '/cp/collections/pages/tree',
                blueprints: [],
                sites: [{ handle: 'default', name: 'Fieldnotes Journal', locale: 'en', code: 'EN' }],
                permissions: { canCreate: true, canEdit: true, canPublish: true, canDelete: true },
            },
            site: 'default',
            siteDomain: 'fieldnotes.dev',
            routePattern: '/{parent_uri}/{slug}',
            maxDepth: 32,
            totalPages: 2,
            etag: 'tree-etag-1',
            saveUrl: '/cp/collections/pages/tree',
            tree: [
                {
                    entryId: 'p_about',
                    title: 'About',
                    slug: 'about',
                    uri: '/about',
                    status: 'published',
                    blueprintTitle: 'Page',
                    updatedLabel: 'Today, 10:00',
                    updatedRelative: '2h ago',
                    editUrl: '/cp/collections/pages/entries/p_about',
                    children: [],
                },
                {
                    entryId: 'p_team',
                    title: 'Team',
                    slug: 'team',
                    uri: '/team',
                    status: 'published',
                    blueprintTitle: 'Page',
                    updatedLabel: 'Today, 10:00',
                    updatedRelative: '2h ago',
                    editUrl: '/cp/collections/pages/entries/p_team',
                    children: [],
                },
            ],
        };

        render(
            <TooltipProvider>
                <EntriesTree {...treePayload} />
            </TooltipProvider>,
        );

        expect(screen.getByText('/team')).toBeInTheDocument();

        // Indent Team under About via Alt+ArrowRight -> live URI updates immediately to /about/team!
        const teamRow = screen.getByRole('treeitem', { name: /team/i });
        fireEvent.keyDown(teamRow, { key: 'ArrowRight', altKey: true });

        await waitFor(() => {
            expect(screen.getByText('/about/team')).toBeInTheDocument();
        });

        // Save tree triggers router.put('/cp/collections/pages/tree', ...) with nested structure!
        fireEvent.click(screen.getByRole('button', { name: /save tree/i }));

        await waitFor(() => {
            expect(mockPut).toHaveBeenCalledTimes(1);
        });
        expect(mockPut.mock.calls[0][0]).toBe('/cp/collections/pages/tree');
        expect(mockPut.mock.calls[0][1]).toEqual({
            site: 'default',
            expectedEtag: 'tree-etag-1',
            tree: [
                {
                    entry: 'p_about',
                    children: [{ entry: 'p_team', children: [] }],
                },
            ],
        });
    });
});
