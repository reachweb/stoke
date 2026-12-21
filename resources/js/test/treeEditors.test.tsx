import * as React from 'react';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { TreeBuilder, type ActiveTreeDragInfo } from '@/components/editor/TreeBuilder';
import { TooltipProvider } from '@/components/ui/tooltip';
import { resetSaveScopeRegistryForTest } from '@/hooks/useHotkeys';
import type { TreeItemNode } from '@/lib/treeDnd';
import EntriesTree from '@/pages/Entries/Tree';
import NavigationsEdit from '@/pages/Navigations/Edit';
import type {
    CollectionTreeNodeDto,
    CollectionTreePayload,
    ElementSummary,
    NavigationEditPayload,
    NavItemDto,
} from '@/types/blueprint';
import type { SharedPageProps } from '@/types/inertia';

// ============================================================================
// Mocks
// ============================================================================

type BeforeVisitEvent = {
    detail: { visit: { url: URL; prefetch: boolean } };
    preventDefault: ReturnType<typeof vi.fn>;
};

interface PutOptions {
    onSuccess: () => void;
    onError: (errors: Record<string, string>) => void;
    onFinish: () => void;
}

const mockVisit = vi.fn();
const mockPut = vi.fn();
const mockToast = vi.fn();
const mockToastError = vi.fn();
const beforeHandlers = new Set<(event: BeforeVisitEvent) => void>();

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
        navigationsCount: 2,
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
    toast: Object.assign((...args: unknown[]) => mockToast(...args), {
        success: vi.fn(),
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
        on: (name: string, cb: (event: BeforeVisitEvent) => void) => {
            if (name !== 'before') return () => {};
            beforeHandlers.add(cb);
            return () => {
                beforeHandlers.delete(cb);
            };
        },
    },
}));

// ============================================================================
// Helpers
// ============================================================================

const ROW_HEIGHT = 42;

/**
 * jsdom has no layout, so give each sortable row (direct child of `role="tree"`) a stacked
 * rect, and put the DragOverlay over the row it was lifted from. That is enough geometry for
 * dnd-kit's KeyboardSensor and `closestCenter` collision detection to behave like a browser.
 */
function installRowGeometry() {
    const original = HTMLElement.prototype.getBoundingClientRect;
    return vi
        .spyOn(HTMLElement.prototype, 'getBoundingClientRect')
        .mockImplementation(function (this: HTMLElement) {
            const parent = this.parentElement;
            if (parent?.getAttribute('role') === 'tree') {
                const index = Array.from(parent.children).indexOf(this);
                return new DOMRect(0, index * ROW_HEIGHT, 600, ROW_HEIGHT);
            }
            if (this.hasAttribute('data-stoke-floating-overlay')) {
                const rows = Array.from(document.querySelectorAll('[role="tree"] > div'));
                const index = rows.findIndex((r) => r.textContent?.includes('Moving from here'));
                return new DOMRect(0, Math.max(0, index) * ROW_HEIGHT, 600, ROW_HEIGHT);
            }
            return original.call(this);
        });
}

async function flush() {
    await act(async () => {
        await new Promise((resolve) => setTimeout(resolve, 0));
    });
}

/** dnd-kit KeyboardSensor: Space on the grip handle picks the row up. */
async function pickUp(label: string) {
    fireEvent.keyDown(screen.getByRole('button', { name: `Drag ${label}` }), {
        code: 'Space',
        key: ' ',
    });
    await flush();
}

/** Once a drag is active, dnd-kit listens for keydown on the document. */
async function press(code: string) {
    fireEvent.keyDown(document, { code, key: code });
    await flush();
}

function openMenu(trigger: HTMLElement) {
    fireEvent.pointerDown(trigger, { button: 0, ctrlKey: false, pointerType: 'mouse' });
}

async function chooseMenuItem(
    trigger: HTMLElement,
    name: RegExp | string,
    role: 'menuitem' | 'menuitemradio' = 'menuitem',
) {
    openMenu(trigger);
    const item = await screen.findByRole(role, { name });
    fireEvent.click(item);
    await waitFor(() => expect(screen.queryByRole('menu')).not.toBeInTheDocument());
}

function liveRegion() {
    return screen.getByTestId('tree-live-region');
}

function rowById(id: string): HTMLElement {
    const row = screen
        .getAllByRole('treeitem')
        .find((r) => r.getAttribute('data-tree-item-id') === id);
    if (!row) throw new Error(`No tree row ${id}`);
    return row;
}

function rowIds(): Array<string | null> {
    return screen.getAllByRole('treeitem').map((r) => r.getAttribute('data-tree-item-id'));
}

function fireBeforeVisit(url: string, prefetch = false): BeforeVisitEvent {
    const event: BeforeVisitEvent = {
        detail: { visit: { url: new URL(url, 'http://localhost'), prefetch } },
        preventDefault: vi.fn(),
    };
    act(() => {
        for (const handler of beforeHandlers) handler(event);
    });
    return event;
}

function lastPutOptions(): PutOptions {
    return mockPut.mock.calls[mockPut.mock.calls.length - 1][2] as PutOptions;
}

function finishVisit(callIndex: number) {
    (mockVisit.mock.calls[callIndex][1] as { onFinish: () => void }).onFinish();
}

function node(
    id: string,
    label: string,
    children: TreeItemNode<null>[] = [],
): TreeItemNode<null> {
    return { id, label, collapsed: false, meta: null, children };
}

function shapeOf(items: readonly TreeItemNode<null>[]): unknown {
    return items.map((n) => (n.children.length ? { [n.id]: shapeOf(n.children) } : n.id));
}

interface HarnessProps {
    initial: TreeItemNode<null>[];
    maxDepth?: number;
    disabled?: boolean;
    withMenuActions?: boolean;
    onSelectId?: (id: string) => void;
    onExtra?: (n: TreeItemNode<null>) => void;
    onAddChild?: (n: TreeItemNode<null>) => void;
    onDelete?: (n: TreeItemNode<null>) => void;
}

function Harness({
    initial,
    maxDepth = 3,
    disabled,
    withMenuActions,
    onSelectId,
    onExtra,
    onAddChild,
    onDelete,
}: HarnessProps) {
    const [items, setItems] = React.useState(initial);
    const [drag, setDrag] = React.useState<ActiveTreeDragInfo<null> | null>(null);
    const [selected, setSelected] = React.useState<string | null>(null);
    return (
        <>
            <TreeBuilder
                items={items}
                onChange={setItems}
                maxDepth={maxDepth}
                ariaLabel="Harness"
                disabled={disabled}
                selectedId={selected}
                onSelectId={(id) => {
                    setSelected(id);
                    onSelectId?.(id);
                }}
                onDragProjectionChange={setDrag}
                getExtraRowActions={
                    withMenuActions
                        ? () => [{ label: 'Open details', onSelect: (n) => onExtra?.(n) }]
                        : undefined
                }
                onAddChild={withMenuActions ? (n) => onAddChild?.(n) : undefined}
                onDeleteItem={withMenuActions ? (n) => onDelete?.(n) : undefined}
                renderRowContent={(item, opts) => (
                    <span
                        data-testid={`row-${item.id}`}
                        data-drop-parent={String(opts.isDropTargetParent)}
                        data-descendants={opts.descendantCount}
                    >
                        {item.node.label}
                    </span>
                )}
                renderDragOverlay={(n, projection, parentLabel) => (
                    <span data-testid="overlay">
                        {`${n.label}|L${(projection?.depth ?? -1) + 1}|${parentLabel ?? 'root'}`}
                    </span>
                )}
                emptyState={<p>Nothing here yet</p>}
            />
            <output data-testid="drag-info">
                {drag
                    ? `${drag.activeNode.label}>${drag.overId}>${drag.parentLabel ?? 'root'}`
                    : 'idle'}
            </output>
            <output data-testid="shape">{JSON.stringify(shapeOf(items))}</output>
        </>
    );
}

function shape(): unknown {
    return JSON.parse(screen.getByTestId('shape').textContent ?? '[]');
}

let rectSpy: ReturnType<typeof installRowGeometry>;

beforeEach(() => {
    rectSpy = installRowGeometry();
    mockVisit.mockReset();
    mockPut.mockReset();
    mockToast.mockReset();
    mockToastError.mockReset();
    resetSaveScopeRegistryForTest();
});

afterEach(() => {
    rectSpy.mockRestore();
    vi.unstubAllGlobals();
});

// ============================================================================
// 1. TreeBuilder
// ============================================================================

describe('TreeBuilder keyboard drag-and-drop (dnd-kit KeyboardSensor)', () => {
    it('picks a row up with Space, nests it with ArrowRight, and drops it with Space', async () => {
        render(<Harness initial={[node('a', 'Alpha'), node('b', 'Beta')]} />);

        await pickUp('Beta');
        expect(screen.getByText('Moving from here')).toBeInTheDocument();
        expect(screen.getByTestId('drag-info')).toHaveTextContent('Beta>b>root');
        expect(screen.getByTestId('overlay')).toHaveTextContent('Beta|L1|root');

        await press('ArrowRight');
        expect(screen.getByTestId('drag-info')).toHaveTextContent('Beta>b>Alpha');
        expect(screen.getByTestId('overlay')).toHaveTextContent('Beta|L2|Alpha');
        expect(screen.getByTestId('row-a')).toHaveAttribute('data-drop-parent', 'true');

        await press('Space');
        expect(shape()).toEqual([{ a: ['b'] }]);
        expect(screen.getByTestId('drag-info')).toHaveTextContent('idle');
        expect(screen.queryByText('Moving from here')).not.toBeInTheDocument();
        await waitFor(() =>
            expect(liveRegion()).toHaveTextContent('Nested Beta inside Alpha at level 2.'),
        );
    });

    it('reorders with ArrowDown, showing the root drop guide on the row it passes', async () => {
        render(
            <Harness initial={[node('a', 'Alpha'), node('b', 'Beta'), node('c', 'Gamma')]} />,
        );

        await pickUp('Alpha');
        await press('ArrowDown');
        expect(screen.getByTestId('tree-drop-indicator')).toHaveTextContent(
            'Place at root · Level 1',
        );
        expect(screen.getByTestId('drag-info')).toHaveTextContent('Alpha>b>root');
        // dnd-kit's own screen-reader live region narrates the move.
        expect(await screen.findByText('Alpha is over Beta.')).toBeInTheDocument();

        await press('Space');
        expect(shape()).toEqual(['b', 'a', 'c']);
        expect(screen.queryByTestId('tree-drop-indicator')).not.toBeInTheDocument();
        expect(await screen.findByText('Dropped Alpha.')).toBeInTheDocument();
        await waitFor(() => expect(liveRegion()).toHaveTextContent('Moved Alpha to root level.'));
    });

    it('moves up then right to nest under the new previous sibling', async () => {
        render(
            <Harness initial={[node('a', 'Alpha'), node('b', 'Beta'), node('c', 'Gamma')]} />,
        );

        await pickUp('Gamma');
        await press('ArrowUp');
        await press('ArrowRight');
        expect(screen.getByTestId('tree-drop-indicator')).toHaveTextContent(
            'Nest inside "Alpha" · Level 2',
        );

        await press('Space');
        expect(shape()).toEqual([{ a: ['c'] }, 'b']);
    });

    it('outdents a child to the root with ArrowLeft during a drag', async () => {
        render(
            <Harness
                initial={[node('docs', 'Docs', [node('guides', 'Guides')]), node('about', 'About')]}
            />,
        );

        await pickUp('Guides');
        await press('ArrowLeft');
        expect(screen.getByTestId('drag-info')).toHaveTextContent('Guides>guides>root');

        await press('Space');
        expect(shape()).toEqual(['docs', 'guides', 'about']);
        await waitFor(() => expect(liveRegion()).toHaveTextContent('Moved Guides to root level.'));
    });

    it('cancels with Escape and leaves the tree untouched', async () => {
        render(<Harness initial={[node('a', 'Alpha'), node('b', 'Beta')]} />);

        await pickUp('Beta');
        await press('ArrowRight');
        await press('Escape');

        expect(shape()).toEqual(['a', 'b']);
        expect(screen.getByTestId('drag-info')).toHaveTextContent('idle');
        expect(screen.queryByText('Moving from here')).not.toBeInTheDocument();
        expect(await screen.findByText(/cancelled moving beta/i)).toBeInTheDocument();
    });

    it('refuses to drop a subtree that can never fit under maxDepth', async () => {
        // maxDepth 1 with a parent already holding a child: no position satisfies the limit.
        render(
            <Harness
                maxDepth={1}
                initial={[node('p', 'Parent', [node('k', 'Kid')]), node('q', 'Other')]}
            />,
        );

        await pickUp('Parent');
        // The dragged parent's children are hidden while it moves (cycle guard).
        expect(screen.queryByTestId('row-k')).not.toBeInTheDocument();
        await press('ArrowDown');
        expect(screen.getByTestId('tree-drop-indicator')).toHaveTextContent(
            'Cannot drop · max depth 1',
        );

        await press('Space');
        expect(shape()).toEqual([{ p: ['k'] }, 'q']);
        await waitFor(() =>
            expect(liveRegion()).toHaveTextContent(
                'Cannot move Parent: maximum depth of 1 reached.',
            ),
        );
    });

    it('shows the clamp pill when dragging deeper than maxDepth allows', async () => {
        render(
            <Harness
                maxDepth={1}
                initial={[node('a', 'Alpha'), node('b', 'Beta'), node('c', 'Gamma')]}
            />,
        );

        await pickUp('Beta');
        await press('ArrowDown');
        await press('ArrowRight');
        expect(screen.getByTestId('tree-drop-indicator')).toHaveTextContent(
            'Max depth 1 · Level 1',
        );

        await press('Space');
        // Clamped to root: Beta lands after Gamma, still flat.
        expect(shape()).toEqual(['a', 'c', 'b']);
    });
});

describe('TreeBuilder roving focus, Alt shortcuts, chevrons, and row menu', () => {
    const nested = () => [
        node('docs', 'Docs', [node('guides', 'Guides'), node('api', 'API')]),
        node('about', 'About'),
    ];

    it('moves focus with arrows, Home and End, and selects with Enter or click', async () => {
        const onSelectId = vi.fn();
        render(<Harness initial={nested()} onSelectId={onSelectId} />);
        const row = (name: string) => screen.getByRole('treeitem', { name });

        // First row owns the roving tabindex.
        expect(row('Docs')).toHaveAttribute('tabindex', '0');
        expect(row('About')).toHaveAttribute('tabindex', '-1');

        fireEvent.keyDown(row('Docs'), { key: 'ArrowDown' });
        await waitFor(() => expect(row('Guides')).toHaveFocus());

        fireEvent.keyDown(row('Guides'), { key: 'ArrowUp' });
        await waitFor(() => expect(row('Docs')).toHaveFocus());

        // ArrowUp at the very top is a no-op.
        fireEvent.keyDown(row('Docs'), { key: 'ArrowUp' });
        expect(row('Docs')).toHaveAttribute('tabindex', '0');

        fireEvent.keyDown(row('Docs'), { key: 'End' });
        await waitFor(() => expect(row('About')).toHaveFocus());

        // ArrowDown at the bottom is a no-op.
        fireEvent.keyDown(row('About'), { key: 'ArrowDown' });
        expect(row('About')).toHaveAttribute('tabindex', '0');

        fireEvent.keyDown(row('About'), { key: 'Home' });
        await waitFor(() => expect(row('Docs')).toHaveFocus());

        // ArrowRight on an expanded parent jumps to its first child.
        fireEvent.keyDown(row('Docs'), { key: 'ArrowRight' });
        await waitFor(() => expect(row('Guides')).toHaveFocus());

        // ArrowLeft on a child returns to the parent.
        fireEvent.keyDown(row('Guides'), { key: 'ArrowLeft' });
        await waitFor(() => expect(row('Docs')).toHaveFocus());

        fireEvent.keyDown(row('Docs'), { key: 'Enter' });
        expect(onSelectId).toHaveBeenCalledWith('docs');
        expect(row('Docs')).toHaveAttribute('aria-selected', 'true');

        fireEvent.click(row('About'));
        expect(onSelectId).toHaveBeenLastCalledWith('about');
        expect(row('About')).toHaveAttribute('tabindex', '0');
    });

    it('collapses and expands with ArrowLeft / ArrowRight and announces it', async () => {
        render(<Harness initial={nested()} />);
        const docs = () => screen.getByRole('treeitem', { name: 'Docs' });
        expect(docs()).toHaveAttribute('aria-expanded', 'true');

        fireEvent.keyDown(docs(), { key: 'ArrowLeft' });
        expect(docs()).toHaveAttribute('aria-expanded', 'false');
        expect(screen.queryByRole('treeitem', { name: 'Guides' })).not.toBeInTheDocument();
        expect(screen.getByTestId('row-docs')).toHaveAttribute('data-descendants', '2');
        await waitFor(() => expect(liveRegion()).toHaveTextContent('Docs collapsed.'));

        // ArrowLeft on a collapsed root parent has nowhere to go.
        fireEvent.keyDown(docs(), { key: 'ArrowLeft' });
        expect(docs()).toHaveAttribute('aria-expanded', 'false');

        fireEvent.keyDown(docs(), { key: 'ArrowRight' });
        expect(docs()).toHaveAttribute('aria-expanded', 'true');
        await waitFor(() => expect(liveRegion()).toHaveTextContent('Docs expanded, 2 items.'));

        // Leaves ignore ArrowRight.
        fireEvent.keyDown(screen.getByRole('treeitem', { name: 'About' }), { key: 'ArrowRight' });
        expect(shape()).toEqual([{ docs: ['guides', 'api'] }, 'about']);
    });

    it('toggles subtrees with the chevron button', async () => {
        render(<Harness initial={nested()} />);

        fireEvent.click(screen.getByRole('button', { name: 'Collapse Docs' }));
        expect(screen.queryByRole('treeitem', { name: 'API' })).not.toBeInTheDocument();
        await waitFor(() => expect(liveRegion()).toHaveTextContent('Docs collapsed.'));

        fireEvent.click(screen.getByRole('button', { name: 'Expand Docs' }));
        expect(screen.getByRole('treeitem', { name: 'API' })).toBeInTheDocument();
        await waitFor(() => expect(liveRegion()).toHaveTextContent('Docs expanded, 2 items.'));
    });

    it('moves rows with Alt+ArrowUp / Alt+ArrowDown and announces edge refusals', async () => {
        render(<Harness initial={[node('a', 'Alpha'), node('b', 'Beta')]} />);
        const row = (name: string) => screen.getByRole('treeitem', { name });

        fireEvent.keyDown(row('Beta'), { key: 'ArrowUp', altKey: true });
        expect(shape()).toEqual(['b', 'a']);
        await waitFor(() => expect(row('Beta')).toHaveFocus());

        fireEvent.keyDown(row('Beta'), { key: 'ArrowUp', altKey: true });
        expect(shape()).toEqual(['b', 'a']);
        await waitFor(() =>
            expect(liveRegion()).toHaveTextContent('Beta is already at the top of level 1.'),
        );

        fireEvent.keyDown(row('Beta'), { key: 'ArrowDown', altKey: true });
        expect(shape()).toEqual(['a', 'b']);

        fireEvent.keyDown(row('Beta'), { key: 'ArrowDown', altKey: true });
        await waitFor(() =>
            expect(liveRegion()).toHaveTextContent('Beta is already at the bottom of level 1.'),
        );

        fireEvent.keyDown(row('Beta'), { key: 'ArrowLeft', altKey: true });
        await waitFor(() =>
            expect(liveRegion()).toHaveTextContent('Beta is already at the root level.'),
        );

        // Other Alt combos are swallowed without changing anything.
        fireEvent.keyDown(row('Beta'), { key: 'Home', altKey: true });
        expect(shape()).toEqual(['a', 'b']);
    });

    it('ignores Alt shortcuts, collapse controls, and disables handles when the tree is disabled', () => {
        render(
            <Harness
                disabled
                initial={[node('a', 'Alpha', [node('a1', 'Alpha Child')]), node('b', 'Beta')]}
            />,
        );

        fireEvent.keyDown(screen.getByRole('treeitem', { name: 'Beta' }), {
            key: 'ArrowUp',
            altKey: true,
        });
        fireEvent.keyDown(screen.getByRole('treeitem', { name: 'Beta' }), {
            key: 'ArrowRight',
            altKey: true,
        });
        expect(shape()).toEqual([{ a: ['a1'] }, 'b']);
        expect(screen.getByRole('button', { name: 'Drag Beta' })).toBeDisabled();
        expect(screen.getByRole('button', { name: 'Actions for Beta' })).toBeDisabled();

        // Collapse chevron and ArrowLeft must not mutate state while disabled.
        const collapseBtn = screen.getByRole('button', { name: 'Collapse Alpha' });
        expect(collapseBtn).toBeDisabled();
        fireEvent.click(collapseBtn);
        fireEvent.keyDown(screen.getByRole('treeitem', { name: 'Alpha' }), { key: 'ArrowLeft' });
        expect(screen.getByRole('treeitem', { name: 'Alpha Child' })).toBeInTheDocument();
        expect(shape()).toEqual([{ a: ['a1'] }, 'b']);
    });

    it('runs every overflow menu action through the same reducers', async () => {
        const onExtra = vi.fn();
        const onAddChild = vi.fn();
        const onDelete = vi.fn();
        render(
            <Harness
                withMenuActions
                maxDepth={2}
                onExtra={onExtra}
                onAddChild={onAddChild}
                onDelete={onDelete}
                initial={[node('a', 'Alpha'), node('b', 'Beta'), node('c', 'Gamma')]}
            />,
        );
        const actions = (label: string) =>
            screen.getByRole('button', { name: `Actions for ${label}` });

        await chooseMenuItem(actions('Beta'), /open details/i);
        expect(onExtra).toHaveBeenCalledWith(expect.objectContaining({ id: 'b' }));

        await chooseMenuItem(actions('Beta'), /move up/i);
        expect(shape()).toEqual(['b', 'a', 'c']);

        await chooseMenuItem(actions('Beta'), /move down/i);
        expect(shape()).toEqual(['a', 'b', 'c']);

        // Outdent is disabled at root level.
        openMenu(actions('Beta'));
        expect(await screen.findByRole('menuitem', { name: /outdent/i })).toHaveAttribute(
            'data-disabled',
        );
        fireEvent.keyDown(screen.getByRole('menu'), { key: 'Escape' });
        await waitFor(() => expect(screen.queryByRole('menu')).not.toBeInTheDocument());

        await chooseMenuItem(actions('Beta'), /indent under previous/i);
        expect(shape()).toEqual([{ a: ['b'] }, 'c']);
        await waitFor(() =>
            expect(liveRegion()).toHaveTextContent('Nested Beta inside Alpha at level 2.'),
        );

        // At depth 1 of maxDepth 2, "Add child" would exceed the limit.
        openMenu(actions('Beta'));
        expect(await screen.findByRole('menuitem', { name: /add child/i })).toHaveAttribute(
            'data-disabled',
        );
        fireEvent.click(screen.getByRole('menuitem', { name: /outdent/i }));
        expect(shape()).toEqual(['a', 'b', 'c']);
        await waitFor(() => expect(screen.queryByRole('menu')).not.toBeInTheDocument());

        await chooseMenuItem(actions('Alpha'), /add child/i);
        expect(onAddChild).toHaveBeenCalledWith(expect.objectContaining({ id: 'a' }));

        await chooseMenuItem(actions('Gamma'), /delete/i);
        expect(onDelete).toHaveBeenCalledWith(expect.objectContaining({ id: 'c' }));
    });

    it('renders the empty state instead of a tree when there are no items', () => {
        render(<Harness initial={[]} />);
        expect(screen.getByText('Nothing here yet')).toBeInTheDocument();
        expect(screen.queryByRole('tree')).not.toBeInTheDocument();
    });
});

// ============================================================================
// 2. Entries/Tree page
// ============================================================================

function pageDto(
    entryId: string,
    title: string,
    slug: string,
    uri: string,
    status = 'published',
    children: CollectionTreeNodeDto[] = [],
): CollectionTreeNodeDto {
    return {
        entryId,
        title,
        slug,
        uri,
        status,
        blueprintTitle: 'Page',
        updatedLabel: 'Today, 10:00',
        updatedRelative: '2h ago',
        editUrl: `/cp/collections/pages/entries/${entryId}`,
        children,
    };
}

function treePayload(overrides: Partial<CollectionTreePayload> = {}): CollectionTreePayload {
    return {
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
        maxDepth: 4,
        totalPages: 4,
        etag: 'tree-etag-1',
        saveUrl: '/cp/collections/pages/tree',
        tree: [
            pageDto('p_home', 'Home', 'home', '/'),
            pageDto('p_about', 'About', 'about', '/about', 'published', [
                pageDto('p_history', 'History', 'history', '/about/history', 'draft'),
            ]),
            pageDto('p_team', 'Team', 'team', '/team', 'in_review'),
        ],
        ...overrides,
    };
}

function renderTreePage(payload = treePayload()) {
    return render(
        <TooltipProvider>
            <EntriesTree {...payload} />
        </TooltipProvider>,
    );
}

function makeTreeDirty() {
    fireEvent.keyDown(rowById('p_team'), { key: 'ArrowUp', altKey: true });
}

describe('Entries/Tree page', () => {
    it('collapses and expands every parent and shows the hidden-descendant badge', () => {
        renderTreePage();
        expect(screen.getByText('/about/history')).toBeInTheDocument();

        fireEvent.click(screen.getByRole('button', { name: /collapse all/i }));
        expect(screen.queryByText('/about/history')).not.toBeInTheDocument();
        expect(within(rowById('p_about')).getByText('1')).toBeInTheDocument();
        // Collapsing is view state only, so the tree stays clean.
        expect(screen.queryByText('Unsaved tree order')).not.toBeInTheDocument();

        fireEvent.click(screen.getByRole('button', { name: /expand all/i }));
        expect(screen.getByText('/about/history')).toBeInTheDocument();
    });

    it('filters by status, locks reordering while filtered, and shows a filtered empty state', async () => {
        renderTreePage();

        await chooseMenuItem(
            screen.getByRole('button', { name: /all statuses/i }),
            'Draft',
            'menuitemradio',
        );
        // Ancestors of a match stay visible so the hierarchy still reads correctly.
        expect(rowIds()).toEqual(['p_about', 'p_history']);
        expect(screen.getByText(/showing draft pages only/i)).toBeInTheDocument();
        expect(screen.getByRole('button', { name: 'Drag History' })).toBeDisabled();
        expect(screen.getByRole('button', { name: 'Collapse About' })).toBeDisabled();
        expect(screen.getByRole('button', { name: /collapse all/i })).toBeDisabled();

        // Attempting to collapse a filtered parent (via click or ArrowLeft) must NOT replace
        // the full stored tree with the filtered subset or drop hidden pages.
        fireEvent.click(screen.getByRole('button', { name: 'Collapse About' }));
        fireEvent.keyDown(rowById('p_about'), { key: 'ArrowLeft' });
        fireEvent.keyDown(rowById('p_history'), { key: 'ArrowLeft', altKey: true });
        expect(screen.queryByText('Unsaved tree order')).not.toBeInTheDocument();

        // Clearing the status filter restores all four pages intact.
        await chooseMenuItem(
            screen.getByRole('button', { name: /^draft$/i }),
            'All statuses',
            'menuitemradio',
        );
        expect(rowIds()).toEqual(['p_home', 'p_about', 'p_history', 'p_team']);
        expect(screen.queryByText('Unsaved tree order')).not.toBeInTheDocument();

        await chooseMenuItem(
            screen.getByRole('button', { name: /all statuses/i }),
            'Scheduled',
            'menuitemradio',
        );
        expect(screen.getByText('No scheduled pages found.')).toBeInTheDocument();
        expect(screen.queryByRole('treeitem')).not.toBeInTheDocument();
    });

    it('discards unsaved order back to the server tree', () => {
        renderTreePage();
        makeTreeDirty();
        expect(screen.getByText('Unsaved tree order')).toBeInTheDocument();
        expect(rowIds()).toEqual(['p_home', 'p_team', 'p_about', 'p_history']);
        // "New Page" is hidden while the order is dirty.
        expect(screen.queryByRole('link', { name: /new page/i })).not.toBeInTheDocument();

        fireEvent.click(screen.getByRole('button', { name: 'Discard' }));
        expect(screen.queryByText('Unsaved tree order')).not.toBeInTheDocument();
        expect(mockToast).toHaveBeenCalledWith('Unsaved tree changes discarded.');
        expect(rowIds()).toEqual(['p_home', 'p_about', 'p_history', 'p_team']);
    });

    it('surfaces server errors on save and clears the dirty state on success', async () => {
        renderTreePage();
        makeTreeDirty();

        fireEvent.click(screen.getByRole('button', { name: /save tree/i }));
        expect(mockPut).toHaveBeenCalledTimes(1);
        expect(screen.getByRole('button', { name: /saving/i })).toBeDisabled();

        act(() => {
            lastPutOptions().onError({ tree: 'Tree was changed by someone else.' });
            lastPutOptions().onFinish();
        });
        expect(mockToastError).toHaveBeenCalledWith('Tree was changed by someone else.');
        expect(screen.getByText('Unsaved tree order')).toBeInTheDocument();

        fireEvent.click(screen.getByRole('button', { name: /save tree/i }));
        act(() => {
            lastPutOptions().onError({});
            lastPutOptions().onFinish();
        });
        expect(mockToastError).toHaveBeenLastCalledWith('Unable to save page tree.');

        // Cmd+S goes through the save scope registry.
        fireEvent.keyDown(window, { key: 's', metaKey: true });
        expect(mockPut).toHaveBeenCalledTimes(3);
        act(() => {
            lastPutOptions().onSuccess();
            lastPutOptions().onFinish();
        });
        await waitFor(() =>
            expect(screen.queryByText('Unsaved tree order')).not.toBeInTheDocument(),
        );
    });

    it('opens the entry editor from the row menu', async () => {
        renderTreePage();
        await chooseMenuItem(screen.getByRole('button', { name: 'Actions for Team' }), /edit page/i);
        expect(mockVisit).toHaveBeenCalledWith('/cp/collections/pages/entries/p_team');
    });

    it('guards Inertia visits while dirty: keep editing, discard, and save & leave', async () => {
        renderTreePage();

        // Clean trees never block.
        expect(fireBeforeVisit('/cp/dashboard').preventDefault).not.toHaveBeenCalled();

        makeTreeDirty();
        // Prefetches are ignored.
        expect(fireBeforeVisit('/cp/dashboard', true).preventDefault).not.toHaveBeenCalled();

        const beforeUnload = new Event('beforeunload', { cancelable: true });
        window.dispatchEvent(beforeUnload);
        expect(beforeUnload.defaultPrevented).toBe(true);

        expect(fireBeforeVisit('/cp/dashboard').preventDefault).toHaveBeenCalled();
        const dialog = await screen.findByRole('alertdialog');
        expect(
            within(dialog).getByText(/unsaved ordering changes to the pages/i),
        ).toBeInTheDocument();
        fireEvent.click(within(dialog).getByRole('button', { name: 'Keep editing' }));
        await waitFor(() => expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument());

        fireBeforeVisit('/cp/dashboard');
        fireEvent.click(
            within(await screen.findByRole('alertdialog')).getByRole('button', {
                name: 'Discard changes',
            }),
        );
        expect(mockVisit).toHaveBeenCalledWith('http://localhost/cp/dashboard', expect.any(Object));
        // While the bypassed visit is in flight the guard stays open.
        expect(fireBeforeVisit('/cp/elsewhere').preventDefault).not.toHaveBeenCalled();
        finishVisit(0);

        fireBeforeVisit('/cp/settings');
        fireEvent.click(
            within(await screen.findByRole('alertdialog')).getByRole('button', {
                name: /save & leave/i,
            }),
        );
        await waitFor(() => expect(mockPut).toHaveBeenCalledTimes(1));
        await act(async () => {
            lastPutOptions().onSuccess();
            lastPutOptions().onFinish();
        });
        await waitFor(() =>
            expect(mockVisit).toHaveBeenLastCalledWith(
                'http://localhost/cp/settings',
                expect.any(Object),
            ),
        );
        finishVisit(1);
    });

    it('closes the dialog without leaving when save & leave fails', async () => {
        renderTreePage();
        makeTreeDirty();
        fireBeforeVisit('/cp/settings');
        fireEvent.click(
            within(await screen.findByRole('alertdialog')).getByRole('button', {
                name: /save & leave/i,
            }),
        );
        await waitFor(() => expect(mockPut).toHaveBeenCalledTimes(1));
        await act(async () => {
            lastPutOptions().onError({ tree: 'Conflict' });
            lastPutOptions().onFinish();
        });
        await waitFor(() => expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument());
        expect(mockVisit).not.toHaveBeenCalled();
        expect(mockToastError).toHaveBeenCalledWith('Conflict');
    });

    it('rebuilds the tree when the server sends a new etag', () => {
        const { rerender } = renderTreePage();
        makeTreeDirty();
        expect(screen.getByText('Unsaved tree order')).toBeInTheDocument();

        rerender(
            <TooltipProvider>
                <EntriesTree
                    {...treePayload({
                        etag: 'tree-etag-2',
                        tree: [pageDto('p_team', 'Team', 'team', '/team')],
                        totalPages: 1,
                    })}
                />
            </TooltipProvider>,
        );
        expect(screen.queryByText('Unsaved tree order')).not.toBeInTheDocument();
        expect(rowIds()).toEqual(['p_team']);
        expect(screen.getByText(/1 page · nested URLs/i)).toBeInTheDocument();
    });

    it('renders the empty collection state with a create link', () => {
        renderTreePage(treePayload({ tree: [], totalPages: 0 }));
        expect(screen.getByText('No pages yet.')).toBeInTheDocument();
        expect(screen.queryByRole('button', { name: /collapse all/i })).not.toBeInTheDocument();
        const links = screen.getAllByRole('link', { name: /new page/i });
        expect(links).toHaveLength(2);
        for (const link of links) {
            expect(link).toHaveAttribute('href', '/cp/collections/pages/create');
        }
    });

    it('shows the live DRAGGING panel with the URI after drop during a keyboard drag', async () => {
        renderTreePage();
        expect(screen.getByText('Arranging pages')).toBeInTheDocument();

        await pickUp('Team');
        await press('ArrowRight');
        const panel = screen.getByRole('complementary', { name: /arranging pages guide/i });
        expect(within(panel).getByText('Dragging')).toBeInTheDocument();
        expect(within(panel).getByText('/team')).toBeInTheDocument();
        expect(within(panel).getByText(/\/about\/team/)).toBeInTheDocument();

        await press('Space');
        expect(screen.getByText('Arranging pages')).toBeInTheDocument();
        // Live URIs recompute for the moved row, and the home page keeps "/".
        expect(within(rowById('p_team')).getByText('/about/team')).toBeInTheDocument();
        expect(within(rowById('p_home')).getByText('/')).toBeInTheDocument();
        expect(rowById('p_team')).toHaveAttribute('aria-level', '2');
    });
});

// ============================================================================
// 3. Navigations/Edit page
// ============================================================================

function navDto(
    id: string | null,
    title: string,
    extra: Partial<NavItemDto> = {},
): NavItemDto {
    return {
        id,
        title,
        url: `/${title.toLowerCase()}`,
        resolvedPath: `/${title.toLowerCase()}`,
        isExternal: false,
        visible: true,
        data: {},
        children: [],
        ...extra,
    };
}

const homeEntry: ElementSummary = {
    id: 'entry_home',
    title: 'Home page',
    slug: 'home',
    collection: 'pages',
    collectionTitle: 'Pages',
    blueprint: 'page',
    blueprintTitle: 'Page',
    status: 'published',
    uri: '/',
    initials: 'HP',
    editUrl: '/cp/collections/pages/entries/entry_home',
    jsonUrl: '/cp/api/entries/entry_home',
};

function navPayload(overrides: Partial<NavigationEditPayload> = {}): NavigationEditPayload {
    return {
        navigation: {
            handle: 'main',
            title: 'Main Navigation',
            site: 'default',
            maxDepth: 3,
            sourcePath: 'content/trees/navigations/default/main.yaml',
            fileName: 'main.yaml',
            etag: 'etag-1',
            itemCount: 5,
            saveUrl: '/cp/navigations/main',
            updatedLabel: 'yesterday',
        },
        tree: [
            navDto('nav_home', 'Home', { url: null, entryId: 'entry_home', resolvedPath: '/' }),
            navDto('nav_docs', 'Docs', {
                children: [navDto('nav_guides', 'Guides', { resolvedPath: '/docs/guides' })],
            }),
            navDto('nav_gh', 'GitHub', {
                url: 'https://github.com/stoke',
                resolvedPath: 'https://github.com/stoke',
                isExternal: true,
            }),
            navDto('nav_hidden', 'Hidden', { visible: false }),
        ],
        hydratedEntries: { entry_home: homeEntry },
        navigations: [
            { handle: 'main', title: 'Main Navigation', itemCount: 5, editUrl: '/cp/navigations/main' },
            { handle: 'footer', title: 'Footer', itemCount: 2, editUrl: '/cp/navigations/footer' },
        ],
        canEdit: true,
        ...overrides,
    };
}

function renderNav(payload = navPayload()) {
    return render(
        <TooltipProvider>
            <NavigationsEdit {...payload} />
        </TooltipProvider>,
    );
}

function inspector() {
    return screen.getByRole('complementary', { name: /navigation item details/i });
}

type WireNav = {
    id: string | null;
    title: string;
    url: string | null;
    entryId: string | null;
    target: string | null;
    visible: boolean;
    children: WireNav[];
};

function putTree(): WireNav[] {
    return (mockPut.mock.calls[mockPut.mock.calls.length - 1][1] as { tree: WireNav[] }).tree;
}

describe('Navigations/Edit page', () => {
    it('switches navigations from the title menu and shows header metadata', async () => {
        renderNav();
        expect(screen.getByText('Edited yesterday')).toBeInTheDocument();
        expect(screen.getByText('5 items')).toBeInTheDocument();

        await chooseMenuItem(screen.getByRole('button', { name: /main navigation/i }), /footer/i);
        expect(mockVisit).toHaveBeenCalledWith('/cp/navigations/footer');
    });

    it('toggles the rendered menu preview, which skips hidden items', () => {
        renderNav();
        fireEvent.click(screen.getByRole('button', { name: /preview/i }));
        const preview = screen.getByRole('navigation', { name: 'Navigation preview' });
        expect(within(preview).getByText('Docs')).toBeInTheDocument();
        expect(within(preview).getByText('(1)')).toBeInTheDocument();
        expect(within(preview).queryByText('Hidden')).not.toBeInTheDocument();

        fireEvent.click(screen.getByRole('button', { name: /preview/i }));
        expect(
            screen.queryByRole('navigation', { name: 'Navigation preview' }),
        ).not.toBeInTheDocument();
    });

    it('collapses and expands all items', () => {
        renderNav();
        fireEvent.click(screen.getByRole('button', { name: /collapse all/i }));
        expect(rowIds()).not.toContain('nav_guides');
        fireEvent.click(screen.getByRole('button', { name: /expand all/i }));
        expect(rowIds()).toContain('nav_guides');
    });

    it('edits URL, visibility, and new-tab target in the inspector and saves them', async () => {
        renderNav();
        fireEvent.click(rowById('nav_docs'));
        const panel = inspector();
        expect(within(panel).getByText('Selected item')).toBeInTheDocument();

        const urlInput = within(panel).getByLabelText('URL');
        fireEvent.change(urlInput, { target: { value: 'javascript:alert(1)' } });
        expect(within(panel).getByRole('alert')).toHaveTextContent(/url must start with/i);
        expect(urlInput).toHaveAttribute('aria-invalid', 'true');

        fireEvent.change(urlInput, { target: { value: 'https://docs.example.com' } });
        expect(within(panel).queryByRole('alert')).not.toBeInTheDocument();
        // External URLs get the external-link marker in the row.
        expect(within(rowById('nav_docs')).getByLabelText('External link')).toBeInTheDocument();

        fireEvent.click(within(panel).getByRole('switch', { name: /show in navigation/i }));
        fireEvent.click(within(panel).getByRole('switch', { name: /open in new tab/i }));

        fireEvent.click(screen.getByRole('button', { name: /save navigation/i }));
        expect(mockPut).toHaveBeenCalledTimes(1);
        expect(putTree().find((n) => n.id === 'nav_docs')).toMatchObject({
            url: 'https://docs.example.com',
            visible: false,
            target: '_blank',
        });

        act(() => {
            lastPutOptions().onSuccess();
            lastPutOptions().onFinish();
        });
        await waitFor(() => expect(screen.queryByText('Unsaved changes')).not.toBeInTheDocument());

        // Turning new tab back off clears the target.
        fireEvent.click(within(inspector()).getByRole('switch', { name: /open in new tab/i }));
        fireEvent.click(screen.getByRole('button', { name: /save navigation/i }));
        expect(putTree().find((n) => n.id === 'nav_docs')?.target).toBeNull();
    });

    it('unlinks a linked entry, falling back to a custom URL', () => {
        renderNav();
        // Home is selected by default (first item) and is linked to an entry.
        const panel = inspector();
        expect(within(panel).getByText('Home page')).toBeInTheDocument();
        expect(within(panel).getByLabelText('Resolved path')).toBeDisabled();

        fireEvent.click(within(panel).getByRole('button', { name: 'Unlink' }));
        expect(within(panel).getByText('Choose entry…')).toBeInTheDocument();
        const urlInput = within(panel).getByLabelText('URL');
        expect(urlInput).not.toBeDisabled();
        expect(urlInput).toHaveValue('/');
    });

    it('links an entry from the picker search, renaming a fresh "New Link"', async () => {
        const pricing: ElementSummary = {
            ...homeEntry,
            id: 'entry_pricing',
            title: 'Pricing',
            slug: 'pricing',
            uri: null,
            initials: 'PR',
        };
        const fetchMock = vi.fn(async (url: string) => ({
            ok: true,
            json: async () => ({ items: url.includes('q=zzz') ? [] : [pricing] }),
        }));
        vi.stubGlobal('fetch', fetchMock);

        renderNav();
        fireEvent.click(screen.getByRole('button', { name: /add item/i }));
        expect(within(inspector()).getByLabelText('Title')).toHaveValue('New Link');

        fireEvent.click(within(inspector()).getByRole('button', { name: /choose entry/i }));
        expect(await screen.findByRole('button', { name: /pricing/i })).toBeInTheDocument();
        expect(fetchMock.mock.calls[0][0]).toBe('/cp/api/relations/entries?site=default');

        fireEvent.change(screen.getByPlaceholderText('Search entries…'), {
            target: { value: 'zzz' },
        });
        expect(await screen.findByText('No matching entries.')).toBeInTheDocument();
        expect(fetchMock).toHaveBeenLastCalledWith(
            '/cp/api/relations/entries?q=zzz&site=default',
            expect.objectContaining({ credentials: 'same-origin' }),
        );

        fireEvent.change(screen.getByPlaceholderText('Search entries…'), {
            target: { value: '' },
        });
        fireEvent.click(await screen.findByRole('button', { name: /pricing/i }));
        await waitFor(() =>
            expect(screen.queryByPlaceholderText('Search entries…')).not.toBeInTheDocument(),
        );
        const panel = inspector();
        expect(within(panel).getByLabelText('Title')).toHaveValue('Pricing');
        expect(within(panel).getByLabelText('Resolved path')).toHaveValue('/pricing');
        expect(within(panel).getByText('pages')).toBeInTheDocument();
    });

    it('treats a failed entry search response as no results', async () => {
        vi.stubGlobal(
            'fetch',
            vi.fn(async () => ({ ok: false, json: async () => ({ items: [homeEntry] }) })),
        );
        renderNav();
        fireEvent.click(within(inspector()).getByRole('button', { name: /home page/i }));
        expect(await screen.findByText('No matching entries.')).toBeInTheDocument();
    });

    it('blocks saving with an empty title or an unsafe URL before hitting the server', () => {
        renderNav();
        fireEvent.click(rowById('nav_docs'));
        fireEvent.change(within(inspector()).getByLabelText('Title'), { target: { value: '   ' } });
        fireEvent.click(screen.getByRole('button', { name: /save navigation/i }));
        expect(mockToastError).toHaveBeenCalledWith(
            'Every navigation item requires a non-empty title.',
        );

        fireEvent.change(within(inspector()).getByLabelText('Title'), { target: { value: 'Docs' } });
        fireEvent.change(within(inspector()).getByLabelText('URL'), {
            target: { value: '//evil.example' },
        });
        fireEvent.click(screen.getByRole('button', { name: /save navigation/i }));
        expect(mockToastError).toHaveBeenLastCalledWith(
            'Navigation item "Docs" has an unsafe URL "//evil.example".',
        );

        // The same validation reaches nested children.
        fireEvent.change(within(inspector()).getByLabelText('URL'), { target: { value: '/docs' } });
        fireEvent.click(rowById('nav_guides'));
        fireEvent.change(within(inspector()).getByLabelText('Title'), { target: { value: '' } });
        fireEvent.click(screen.getByRole('button', { name: /save navigation/i }));
        expect(mockToastError).toHaveBeenCalledTimes(3);
        expect(mockPut).not.toHaveBeenCalled();
    });

    it('shows server errors and the fallback message on failed saves', () => {
        renderNav();
        fireEvent.click(screen.getByRole('button', { name: /save navigation/i }));
        expect(screen.getByRole('button', { name: /saving/i })).toBeDisabled();
        act(() => {
            lastPutOptions().onError({ tree: 'Navigation changed on disk.' });
            lastPutOptions().onFinish();
        });
        expect(mockToastError).toHaveBeenCalledWith('Navigation changed on disk.');

        // Clean navigation: the shortcut reports "saved" instead of saving.
        fireEvent.keyDown(window, { key: 's', metaKey: true });
        expect(mockToast).toHaveBeenCalledWith('All changes saved');
        expect(mockPut).toHaveBeenCalledTimes(1);

        fireEvent.click(screen.getByRole('button', { name: /save navigation/i }));
        act(() => {
            lastPutOptions().onError({});
            lastPutOptions().onFinish();
        });
        expect(mockToastError).toHaveBeenLastCalledWith('Unable to save navigation.');
    });

    it('adds children and deletes items from the row menu and the inspector', async () => {
        renderNav();

        await chooseMenuItem(screen.getByRole('button', { name: 'Actions for Docs' }), /add child/i);
        expect(within(inspector()).getByLabelText('Title')).toHaveValue('New Link');
        expect(screen.getByText('6 items')).toBeInTheDocument();

        await chooseMenuItem(screen.getByRole('button', { name: 'Actions for GitHub' }), /delete/i);
        expect(rowIds()).not.toContain('nav_gh');

        // Deleting the selected item through the inspector clears the selection.
        fireEvent.click(within(inspector()).getByRole('button', { name: /remove item/i }));
        expect(screen.getByText('Arranging navigation')).toBeInTheDocument();
        expect(screen.getByText('4 items')).toBeInTheDocument();

        // Cmd+S saves a dirty navigation through the save scope registry.
        fireEvent.keyDown(window, { key: 's', metaKey: true });
        expect(mockPut).toHaveBeenCalledTimes(1);
        expect(putTree().map((n) => n.id)).toEqual(['nav_home', 'nav_docs', 'nav_hidden']);
        expect(putTree()[1].children.map((c) => c.id)).toEqual(['nav_guides']);
    });

    it('discards unsaved changes', () => {
        renderNav();
        fireEvent.click(rowById('nav_docs'));
        fireEvent.change(within(inspector()).getByLabelText('Title'), {
            target: { value: 'Documentation' },
        });
        expect(screen.getByText('Unsaved changes')).toBeInTheDocument();

        fireEvent.click(screen.getByRole('button', { name: 'Discard' }));
        expect(mockToast).toHaveBeenCalledWith('Unsaved navigation changes discarded.');
        expect(screen.queryByText('Unsaved changes')).not.toBeInTheDocument();
        expect(within(inspector()).getByLabelText('Title')).toHaveValue('Docs');
    });

    it('guards Inertia visits while dirty with discard and save & leave', async () => {
        renderNav();
        fireEvent.click(screen.getByRole('button', { name: /add item/i }));

        const beforeUnload = new Event('beforeunload', { cancelable: true });
        window.dispatchEvent(beforeUnload);
        expect(beforeUnload.defaultPrevented).toBe(true);

        expect(
            fireBeforeVisit('/cp/navigations/footer', true).preventDefault,
        ).not.toHaveBeenCalled();
        expect(fireBeforeVisit('/cp/navigations/footer').preventDefault).toHaveBeenCalled();
        const dialog = await screen.findByRole('alertdialog');
        expect(
            within(dialog).getByText('content/trees/navigations/default/main.yaml'),
        ).toBeInTheDocument();
        fireEvent.click(within(dialog).getByRole('button', { name: 'Discard changes' }));
        expect(mockVisit).toHaveBeenCalledWith(
            'http://localhost/cp/navigations/footer',
            expect.any(Object),
        );
        finishVisit(0);

        fireBeforeVisit('/cp/navigations/footer');
        fireEvent.click(
            within(await screen.findByRole('alertdialog')).getByRole('button', {
                name: /save & leave/i,
            }),
        );
        await waitFor(() => expect(mockPut).toHaveBeenCalledTimes(1));
        await act(async () => {
            lastPutOptions().onSuccess();
            lastPutOptions().onFinish();
        });
        await waitFor(() => expect(mockVisit).toHaveBeenCalledTimes(2));
        finishVisit(1);

        // After a failed save & leave the dialog closes and the editor stays put.
        fireEvent.click(screen.getByRole('button', { name: /add item/i }));
        fireBeforeVisit('/cp/navigations/footer');
        fireEvent.click(
            within(await screen.findByRole('alertdialog')).getByRole('button', {
                name: /save & leave/i,
            }),
        );
        await waitFor(() => expect(mockPut).toHaveBeenCalledTimes(2));
        await act(async () => {
            lastPutOptions().onError({ tree: 'nope' });
            lastPutOptions().onFinish();
        });
        await waitFor(() => expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument());
        expect(mockVisit).toHaveBeenCalledTimes(2);
    });

    it('resyncs from the server on a new etag and reselects when the selection vanished', () => {
        const { rerender } = renderNav();
        fireEvent.click(rowById('nav_gh'));
        expect(within(inspector()).getByLabelText('Title')).toHaveValue('GitHub');

        rerender(
            <TooltipProvider>
                <NavigationsEdit
                    {...navPayload({
                        navigation: { ...navPayload().navigation, etag: 'etag-2' },
                        tree: [navDto('nav_blog', 'Blog')],
                        hydratedEntries: undefined as unknown as Record<string, ElementSummary>,
                    })}
                />
            </TooltipProvider>,
        );
        expect(rowIds()).toEqual(['nav_blog']);
        expect(within(inspector()).getByLabelText('Title')).toHaveValue('Blog');
        expect(screen.getByText('1 item')).toBeInTheDocument();
    });

    it('renders read-only and empty states', () => {
        const { unmount } = renderNav(
            navPayload({ canEdit: false, navigations: navPayload().navigations.slice(0, 1) }),
        );
        expect(screen.getByRole('heading', { name: 'Main Navigation' })).toBeInTheDocument();
        expect(screen.queryByRole('button', { name: /add item/i })).not.toBeInTheDocument();
        expect(screen.queryByRole('button', { name: /save navigation/i })).not.toBeInTheDocument();
        expect(within(inspector()).getByLabelText('Title')).toBeDisabled();
        expect(
            within(inspector()).queryByRole('button', { name: /remove item/i }),
        ).not.toBeInTheDocument();
        expect(within(inspector()).queryByRole('button', { name: 'Unlink' })).not.toBeInTheDocument();
        expect(screen.getByRole('button', { name: 'Drag Home' })).toBeDisabled();
        unmount();

        renderNav(navPayload({ tree: [] }));
        expect(screen.getByText('This navigation has no items yet.')).toBeInTheDocument();
        expect(screen.getByText('Arranging navigation')).toBeInTheDocument();
        expect(screen.getByText('0 items')).toBeInTheDocument();
        const addButtons = screen.getAllByRole('button', { name: /add item/i });
        expect(addButtons).toHaveLength(2);
        fireEvent.click(addButtons[1]);
        expect(screen.getByRole('treeitem', { name: /new link/i })).toBeInTheDocument();
    });

    it('shows DRAGGING and the path after drop in the inspector during a keyboard drag', async () => {
        renderNav();

        await pickUp('Hidden');
        await press('ArrowUp');
        await press('ArrowRight');
        const panel = inspector();
        expect(within(panel).getByText('Dragging')).toBeInTheDocument();
        expect(within(panel).getByText('Path after drop')).toBeInTheDocument();
        expect(within(panel).getByText(/\/docs\/hidden/)).toBeInTheDocument();
        expect(within(panel).getByLabelText('Title')).toBeDisabled();
        expect(within(panel).getByText('Release to drop')).toBeInTheDocument();

        await press('Space');
        expect(within(inspector()).getByText('Selected item')).toBeInTheDocument();
        fireEvent.click(screen.getByRole('button', { name: /save navigation/i }));
        const docs = putTree().find((n) => n.id === 'nav_docs');
        expect(docs?.children.map((c) => c.id)).toEqual(['nav_guides', 'nav_hidden']);
    });

    it('does not synthesize persisted IDs for ID-less or newly added navigation items', () => {
        renderNav(
            navPayload({
                tree: [
                    navDto(null, 'Home', { url: '/', resolvedPath: '/' }),
                    navDto('explicit_docs', 'Docs', { url: '/docs', resolvedPath: '/docs' }),
                    navDto(null, 'About', { url: '/about', resolvedPath: '/about' }),
                ],
            }),
        );

        // Starts clean and selects the first ID-less item via its transient UI key.
        expect(screen.queryByText('Unsaved changes')).not.toBeInTheDocument();
        expect(within(inspector()).getByLabelText('Title')).toHaveValue('Home');

        // Adding a new item marks the tree dirty, and saving sends `id: null` for ID-less & new
        // items while preserving explicit YAML IDs.
        fireEvent.click(screen.getByRole('button', { name: /add item/i }));
        fireEvent.click(screen.getByRole('button', { name: /save navigation/i }));

        expect(putTree().map((n) => [n.title, n.id])).toEqual([
            ['Home', null],
            ['Docs', 'explicit_docs'],
            ['About', null],
            ['New Link', null],
        ]);
    });
});
