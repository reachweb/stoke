import * as React from 'react';
import { Head, Link, router, usePage } from '@inertiajs/react';
import {
    Check,
    ChevronsDownUp,
    ChevronsUpDown,
    FileText,
    Folder,
    GripVertical,
    Home,
    ListFilter,
    ListTree,
    Pencil,
    Plus,
    Table2,
} from 'lucide-react';
import { toast } from 'sonner';
import { TreeBuilder, type ActiveTreeDragInfo } from '@/components/editor/TreeBuilder';
import { StatusChip } from '@/components/studio/StatusChip';
import {
    AlertDialog,
    AlertDialogAction,
    AlertDialogCancel,
    AlertDialogContent,
    AlertDialogDescription,
    AlertDialogFooter,
    AlertDialogHeader,
    AlertDialogTitle,
} from '@/components/ui/alert-dialog';
import { Button } from '@/components/ui/button';
import {
    DropdownMenu,
    DropdownMenuContent,
    DropdownMenuRadioGroup,
    DropdownMenuRadioItem,
    DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import { Kbd } from '@/components/ui/kbd';
import { useSaveScope } from '@/hooks/useHotkeys';
import { StudioLayout } from '@/layouts/StudioLayout';
import {
    computeProjectedUri,
    findAncestorChain,
    findTreeNode,
    setAllTreeCollapsed,
    type TreeItemNode,
} from '@/lib/treeDnd';
import { cn } from '@/lib/utils';
import type { CollectionTreeNodeDto, CollectionTreePayload } from '@/types/blueprint';
import type { SharedPageProps } from '@/types/inertia';

interface PageNodeMeta {
    slug: string;
    uri: string;
    status: string;
    blueprintTitle: string;
    updatedLabel: string;
    updatedRelative: string;
    editUrl: string;
}

const STATUS_FILTER_OPTIONS = [
    { value: 'all', label: 'All statuses' },
    { value: 'published', label: 'Published' },
    { value: 'draft', label: 'Draft' },
    { value: 'in_review', label: 'In Review' },
    { value: 'scheduled', label: 'Scheduled' },
] as const;

function dtoToTreeNodes(nodes: readonly CollectionTreeNodeDto[]): TreeItemNode<PageNodeMeta>[] {
    return nodes.map((n) => ({
        id: n.entryId,
        label: n.title,
        collapsed: false,
        meta: {
            slug: n.slug,
            uri: n.uri,
            status: n.status,
            blueprintTitle: n.blueprintTitle,
            updatedLabel: n.updatedLabel,
            updatedRelative: n.updatedRelative,
            editUrl: n.editUrl,
        },
        children: dtoToTreeNodes(n.children ?? []),
    }));
}

interface WireTreeNodePayload {
    entry: string;
    children: WireTreeNodePayload[];
}

function treeNodesToWire(nodes: readonly TreeItemNode<PageNodeMeta>[]): WireTreeNodePayload[] {
    return nodes.map((n) => ({
        entry: n.id,
        children: treeNodesToWire(n.children),
    }));
}

/**
 * Recomputes live nested `{parent_uri}` URIs across the entire page tree mirroring Rust's
 * `CollectionTree::resolve_uris` so every row's URI column updates instantly on reorder/nest!
 */
function recomputeLiveUris(
    nodes: readonly TreeItemNode<PageNodeMeta>[],
    routePattern: string,
    parentUri = '',
): TreeItemNode<PageNodeMeta>[] {
    return nodes.map((node) => {
        const cleanSlug = node.meta.slug.replace(/^\/+|\/+$/g, '');
        const resolvedUri =
            node.meta.slug === 'home' && parentUri === '' && node.meta.uri === '/'
                ? '/'
                : computeProjectedUri(routePattern, parentUri, node.meta.slug);
        const childParentUri =
            !parentUri && !cleanSlug
                ? ''
                : !parentUri
                  ? cleanSlug
                  : !cleanSlug
                    ? parentUri
                    : `${parentUri}/${cleanSlug}`;
        return {
            ...node,
            meta: {
                ...node.meta,
                uri: resolvedUri,
            },
            children: recomputeLiveUris(node.children, routePattern, childParentUri),
        };
    });
}

function filterTreeByStatus(
    nodes: readonly TreeItemNode<PageNodeMeta>[],
    status: string,
): TreeItemNode<PageNodeMeta>[] {
    if (status === 'all') return [...nodes];
    const out: TreeItemNode<PageNodeMeta>[] = [];
    for (const node of nodes) {
        const filteredChildren = filterTreeByStatus(node.children, status);
        if (node.meta.status === status || filteredChildren.length > 0) {
            out.push({
                ...node,
                collapsed: false,
                children: filteredChildren,
            });
        }
    }
    return out;
}

function iconForPageNode(node: TreeItemNode<PageNodeMeta>) {
    if (node.meta.uri === '/') return Home;
    if (node.children.length > 0) return Folder;
    return FileText;
}

function computePageProjectedUri(
    node: TreeItemNode<PageNodeMeta>,
    parentId: string | null,
    allNodes: readonly TreeItemNode<PageNodeMeta>[],
    routePattern: string,
): string {
    if (!parentId) {
        return computeProjectedUri(routePattern, '', node.meta.slug);
    }
    const parent = findTreeNode(allNodes, parentId);
    if (!parent) return node.meta.uri;
    const chain = findAncestorChain(allNodes, parentId) ?? [];
    const parentUri = [...chain, parent]
        .map((anc) => anc.meta.slug.replace(/^\/+|\/+$/g, ''))
        .filter(Boolean)
        .join('/');
    return computeProjectedUri(routePattern, parentUri, node.meta.slug);
}

/**
 * Structured Collection Page Tree page (`T4.9`, Paraframe `frame:zg3jqx80rk`):
 * - Breadcrumb `Collections > Pages`, header `Pages` + `Structured · Max depth N` pill,
 *   `{total} pages · nested URLs follow the tree`, `+ New Page` primary action, and
 *   dirty-state `Discard` + `Save tree` controls when rearranged.
 * - Page tree card with `Expand all` / `Collapse all`, `All statuses` filter, columns
 *   `PAGE | STATUS | URI | EDITED`, collapsed descendant badge (e.g. `Docs [12]`), and
 *   right-side `ARRANGING PAGES` quiet hint panel (switching to live `DRAGGING` + `PATH AFTER DROP`
 *   during drag!).
 */
export default function EntriesTree({
    collection,
    site,
    siteDomain,
    routePattern,
    maxDepth,
    totalPages,
    etag,
    saveUrl,
    tree: initialTreeDto,
}: CollectionTreePayload) {
    const page = usePage<SharedPageProps>();
    const cpPrefix = (page.props.brand?.cpPrefix || '/cp').replace(/\/+$/, '');
    const [tree, setTree] = React.useState<TreeItemNode<PageNodeMeta>[]>(() =>
        dtoToTreeNodes(initialTreeDto),
    );
    const [statusFilter, setStatusFilter] = React.useState<string>('all');
    const [selectedId, setSelectedId] = React.useState<string | null>(null);
    const [activeDrag, setActiveDrag] = React.useState<ActiveTreeDragInfo<PageNodeMeta> | null>(
        null,
    );
    const [saving, setSaving] = React.useState(false);
    const [pendingNavUrl, setPendingNavUrl] = React.useState<string | null>(null);

    const initialSerializedRef = React.useRef(
        JSON.stringify(treeNodesToWire(dtoToTreeNodes(initialTreeDto))),
    );
    const lastSigRef = React.useRef(`${collection.handle}:${site}:${etag ?? ''}`);
    const isOwnSaveRef = React.useRef(false);
    const bypassGuardRef = React.useRef(false);

    React.useEffect(() => {
        const nextSig = `${collection.handle}:${site}:${etag ?? ''}`;
        if (nextSig !== lastSigRef.current) {
            lastSigRef.current = nextSig;
            const rebuilt = dtoToTreeNodes(initialTreeDto);
            setTree(rebuilt);
            initialSerializedRef.current = JSON.stringify(treeNodesToWire(rebuilt));
        }
    }, [collection.handle, etag, initialTreeDto, site]);

    const canEdit = collection.permissions.canEdit;
    const isFiltering = statusFilter !== 'all';

    const handleTreeChange = React.useCallback(
        (nextTree: TreeItemNode<PageNodeMeta>[]) => {
            if (isFiltering || !canEdit || saving) return;
            setTree(recomputeLiveUris(nextTree, routePattern));
        },
        [canEdit, isFiltering, routePattern, saving],
    );

    const currentSerialized = React.useMemo(
        () => JSON.stringify(treeNodesToWire(tree)),
        [tree],
    );
    const isDirty = currentSerialized !== initialSerializedRef.current;

    const displayedTree = React.useMemo(
        () => filterTreeByStatus(tree, statusFilter),
        [statusFilter, tree],
    );

    const allCollapsed = React.useMemo(() => {
        let hasParent = false;
        const check = (nodes: readonly TreeItemNode<PageNodeMeta>[]): boolean => {
            for (const n of nodes) {
                if (n.children.length > 0) {
                    hasParent = true;
                    if (!n.collapsed) return false;
                    if (!check(n.children)) return false;
                }
            }
            return true;
        };
        const res = check(tree);
        return hasParent && res;
    }, [tree]);

    // Dual navigation guard (`R4.1 §5.4`).
    React.useEffect(() => {
        const onBeforeUnload = (e: BeforeUnloadEvent) => {
            if (!isDirty || isOwnSaveRef.current || bypassGuardRef.current) return;
            e.preventDefault();
            e.returnValue = '';
        };
        window.addEventListener('beforeunload', onBeforeUnload);
        return () => window.removeEventListener('beforeunload', onBeforeUnload);
    }, [isDirty]);

    React.useEffect(() => {
        const remove = router.on('before', (event) => {
            if (
                !isDirty ||
                isOwnSaveRef.current ||
                bypassGuardRef.current ||
                event.detail.visit.prefetch
            ) {
                return;
            }
            event.preventDefault();
            setPendingNavUrl(event.detail.visit.url.toString());
        });
        return () => remove();
    }, [isDirty]);

    const handleSaveTree = React.useCallback((): Promise<boolean> => {
        if (saving || !canEdit) return Promise.resolve(false);
        const wireTree = treeNodesToWire(tree);

        return new Promise<boolean>((resolve) => {
            setSaving(true);
            isOwnSaveRef.current = true;
            router.put(
                saveUrl,
                {
                    site,
                    expectedEtag: etag || undefined,
                    tree: wireTree,
                } as unknown as Parameters<typeof router.put>[1],
                {
                    preserveScroll: true,
                    preserveState: true,
                    onSuccess: () => {
                        initialSerializedRef.current = JSON.stringify(wireTree);
                        resolve(true);
                    },
                    onError: (errors: Record<string, string>) => {
                        const first = Object.values(errors)[0];
                        toast.error(first || 'Unable to save page tree.');
                        resolve(false);
                    },
                    onFinish: () => {
                        setSaving(false);
                        isOwnSaveRef.current = false;
                    },
                },
            );
        });
    }, [canEdit, etag, saveUrl, saving, site, tree]);

    useSaveScope({
        scopeId: `collection-tree-${collection.handle}`,
        priority: 0,
        isDirty,
        isSaving: saving,
        enabled: canEdit,
        onSave: () => {
            void handleSaveTree();
        },
    });

    const handleDiscard = () => {
        const original = dtoToTreeNodes(initialTreeDto);
        setTree(original);
        initialSerializedRef.current = JSON.stringify(treeNodesToWire(original));
        toast('Unsaved tree changes discarded.');
    };

    const activeStatusLabel =
        STATUS_FILTER_OPTIONS.find((o) => o.value === statusFilter)?.label ?? 'All statuses';

    return (
        <StudioLayout
            activeSection="collections"
            activeCollectionHandle={collection.handle}
            breadcrumbs={[
                { label: 'Collections', href: `${cpPrefix}/collections` },
                { label: collection.title },
            ]}
            contentClassName="px-4 pb-16 pt-5 lg:px-8 lg:pt-7"
        >
            <Head title={`${collection.title} · Tree`} />

            <div className="mx-auto max-w-[1200px] space-y-5">
                {/* Header (`frame:zg3jqx80rk`) */}
                <div className="flex flex-wrap items-start justify-between gap-4">
                    <div className="min-w-0">
                        <div className="text-[11px] font-medium uppercase tracking-[0.7px] text-ink-muted">
                            Collection
                        </div>
                        <div className="mt-1 flex flex-wrap items-center gap-2.5">
                            <h1 className="text-[26px] font-semibold leading-tight tracking-[-0.02em] text-ink">
                                {collection.title}
                            </h1>
                            <span className="inline-flex items-center gap-1.5 rounded-sm border border-border bg-subtle px-2 py-0.5 text-xs font-medium text-ink-secondary">
                                <ListTree className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />
                                <span>Structured · Max depth {maxDepth}</span>
                            </span>
                        </div>
                        <p className="mt-1.5 text-sm text-ink-muted tabular-nums">
                            {totalPages} {totalPages === 1 ? collection.singularTitle.toLowerCase() : collection.title.toLowerCase()} · nested URLs follow the tree
                        </p>
                    </div>

                    <div className="flex flex-wrap items-center gap-2.5 pt-2">
                        {isDirty && (
                            <div className="flex items-center gap-2.5 text-xs">
                                <span className="inline-flex items-center gap-1.5 text-ink-muted">
                                    <span
                                        className="h-1.5 w-1.5 rounded-full bg-signal"
                                        aria-hidden="true"
                                    />
                                    <span>Unsaved tree order</span>
                                </span>
                                <button
                                    type="button"
                                    disabled={saving}
                                    onClick={handleDiscard}
                                    className="font-medium text-ink-secondary transition-colors hover:text-ink cursor-pointer"
                                >
                                    Discard
                                </button>
                                <Button
                                    type="button"
                                    size="default"
                                    disabled={saving}
                                    onClick={() => void handleSaveTree()}
                                    className="gap-1.5"
                                >
                                    <Check className="h-4 w-4" strokeWidth={2} aria-hidden="true" />
                                    <span>{saving ? 'Saving…' : 'Save Tree'}</span>
                                </Button>
                            </div>
                        )}

                        <Button asChild variant="outline" size="default" className="gap-1.5">
                            <Link href={collection.indexUrl}>
                                <Table2 className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />
                                <span>Table view</span>
                            </Link>
                        </Button>

                        {!isDirty && collection.permissions.canCreate && (
                            <Button asChild size="default" className="gap-1.5">
                                <Link href={collection.createUrl}>
                                    <Plus className="h-4 w-4" strokeWidth={2} aria-hidden="true" />
                                    <span>New {collection.singularTitle}</span>
                                </Link>
                            </Button>
                        )}
                    </div>
                </div>

                {/* Main Two-Column Tree + Hint Panel (`frame:zg3jqx80rk`) */}
                <div className="grid grid-cols-1 items-start gap-5 lg:grid-cols-[minmax(0,1fr)_280px]">
                    {/* Left Page Tree Card */}
                    <div className="overflow-hidden rounded-lg border border-border bg-surface shadow-sm">
                        <div className="flex flex-wrap items-center justify-between gap-2 border-b border-border px-4 py-3">
                            <div className="flex items-baseline gap-2.5">
                                <h2 className="text-sm font-semibold text-ink">Page tree</h2>
                                <span className="font-mono text-xs text-ink-muted">
                                    {siteDomain}
                                </span>
                            </div>

                            <div className="flex items-center gap-1.5">
                                {totalPages > 0 && (
                                    <Button
                                        type="button"
                                        variant="ghost"
                                        size="sm"
                                        disabled={isFiltering}
                                        onClick={() =>
                                            setTree((prev) =>
                                                setAllTreeCollapsed(prev, !allCollapsed),
                                            )
                                        }
                                        className="h-7 gap-1.5 px-2 text-xs text-ink-secondary"
                                    >
                                        {allCollapsed ? (
                                            <>
                                                <ChevronsUpDown className="h-3.5 w-3.5" aria-hidden="true" />
                                                <span>Expand all</span>
                                            </>
                                        ) : (
                                            <>
                                                <ChevronsDownUp className="h-3.5 w-3.5" aria-hidden="true" />
                                                <span>Collapse all</span>
                                            </>
                                        )}
                                    </Button>
                                )}

                                <DropdownMenu>
                                    <DropdownMenuTrigger asChild>
                                        <Button
                                            type="button"
                                            variant={isFiltering ? 'secondary' : 'ghost'}
                                            size="sm"
                                            className="h-7 gap-1.5 px-2 text-xs text-ink-secondary"
                                        >
                                            <ListFilter className="h-3.5 w-3.5" aria-hidden="true" />
                                            <span>{activeStatusLabel}</span>
                                        </Button>
                                    </DropdownMenuTrigger>
                                    <DropdownMenuContent align="end" className="w-40">
                                        <DropdownMenuRadioGroup
                                            value={statusFilter}
                                            onValueChange={setStatusFilter}
                                        >
                                            {STATUS_FILTER_OPTIONS.map((opt) => (
                                                <DropdownMenuRadioItem
                                                    key={opt.value}
                                                    value={opt.value}
                                                >
                                                    {opt.label}
                                                </DropdownMenuRadioItem>
                                            ))}
                                        </DropdownMenuRadioGroup>
                                    </DropdownMenuContent>
                                </DropdownMenu>
                            </div>
                        </div>

                        {isFiltering && (
                            <div className="border-b border-border-row bg-subtle/60 px-4 py-1.5 text-xs text-ink-muted">
                                Showing {activeStatusLabel.toLowerCase()} pages only. Clear status
                                filter to reorder the tree.
                            </div>
                        )}

                        <TreeBuilder<PageNodeMeta>
                            items={displayedTree}
                            onChange={handleTreeChange}
                            maxDepth={maxDepth}
                            ariaLabel={`${collection.title} hierarchy`}
                            disabled={!canEdit || saving || isFiltering}
                            selectedId={selectedId}
                            onSelectId={setSelectedId}
                            onDragProjectionChange={setActiveDrag}
                            getExtraRowActions={() => [
                                {
                                    label: `Edit ${collection.singularTitle.toLowerCase()}`,
                                    icon: (
                                        <Pencil
                                            className="h-3.5 w-3.5 text-ink-muted"
                                            aria-hidden="true"
                                        />
                                    ),
                                    onSelect: (n) => router.visit(n.meta.editUrl),
                                },
                            ]}
                            columnHeader={
                                totalPages > 0 ? (
                                    <div className="hidden grid-cols-[minmax(0,1fr)_130px_180px_96px_28px] items-center gap-3 border-b border-border-row bg-canvas/50 pl-[60px] pr-3 py-2 text-[11px] font-medium uppercase tracking-[0.6px] text-ink-muted md:grid">
                                        <span>Page</span>
                                        <span>Status</span>
                                        <span>URI</span>
                                        <span className="text-right">Edited</span>
                                        <span aria-hidden="true" />
                                    </div>
                                ) : undefined
                            }
                            renderRowContent={(item, { isDropTargetParent, descendantCount }) => {
                                const Icon = iconForPageNode(item.node);
                                return (
                                    <div className="grid min-w-0 flex-1 grid-cols-[minmax(0,1fr)_auto] items-center gap-3 md:grid-cols-[minmax(0,1fr)_130px_180px_96px]">
                                        <div className="flex min-w-0 items-center gap-2">
                                            <Icon
                                                className={cn(
                                                    'h-4 w-4 shrink-0',
                                                    isDropTargetParent
                                                        ? 'text-signal-strong'
                                                        : 'text-ink-muted',
                                                )}
                                                strokeWidth={1.75}
                                                aria-hidden="true"
                                            />
                                            <Link
                                                href={item.node.meta.editUrl}
                                                onClick={(e) => e.stopPropagation()}
                                                className="truncate font-medium text-ink underline-offset-2 transition-colors hover:underline hover:decoration-signal-strong"
                                            >
                                                {item.node.label}
                                            </Link>
                                            {item.node.collapsed && descendantCount > 0 && (
                                                <span className="inline-flex h-5 min-w-[20px] shrink-0 items-center justify-center rounded-sm border border-border bg-subtle px-1.5 font-mono text-[11px] text-ink-muted tabular-nums">
                                                    {descendantCount}
                                                </span>
                                            )}
                                            {isDropTargetParent && (
                                                <span className="shrink-0 rounded-sm bg-subtle px-1.5 py-0.5 text-[11px] font-medium text-ink-secondary">
                                                    Drop target
                                                </span>
                                            )}
                                        </div>

                                        <div className="shrink-0">
                                            <StatusChip status={item.node.meta.status} variant="pill" />
                                        </div>

                                        <div className="hidden truncate font-mono text-xs text-ink-muted md:block">
                                            {item.node.meta.uri}
                                        </div>

                                        <div className="hidden text-right font-mono text-xs text-ink-muted tabular-nums md:block">
                                            {item.node.meta.updatedRelative}
                                        </div>
                                    </div>
                                );
                            }}
                            renderDragOverlay={(node, projection) => {
                                const Icon = iconForPageNode(node);
                                const nextUri = projection
                                    ? computePageProjectedUri(
                                          node,
                                          projection.parentId,
                                          tree,
                                          routePattern,
                                      )
                                    : node.meta.uri;
                                return (
                                    <div className="flex w-[360px] items-center justify-between gap-3 rounded-lg border-2 border-signal-strong bg-surface px-3 py-2 text-[13.5px] shadow-md">
                                        <div className="flex min-w-0 items-center gap-2">
                                            <GripVertical
                                                className="h-3.5 w-3.5 shrink-0 text-signal-strong"
                                                aria-hidden="true"
                                            />
                                            <Icon
                                                className="h-4 w-4 shrink-0 text-ink-muted"
                                                aria-hidden="true"
                                            />
                                            <span className="truncate font-medium text-ink">
                                                {node.label}
                                            </span>
                                        </div>
                                        <span className="shrink-0 font-mono text-xs text-ink-muted">
                                            {nextUri}
                                        </span>
                                    </div>
                                );
                            }}
                            emptyState={
                                <div className="flex flex-col items-center justify-center px-6 py-16 text-center">
                                    <div className="grid h-11 w-11 place-items-center rounded-md border border-border bg-subtle text-ink-muted">
                                        <FileText className="h-5 w-5" strokeWidth={1.75} aria-hidden="true" />
                                    </div>
                                    <p className="mt-4 text-sm text-ink-secondary">
                                        {isFiltering
                                            ? `No ${activeStatusLabel.toLowerCase()} ${collection.title.toLowerCase()} found.`
                                            : `No ${collection.title.toLowerCase()} yet.`}
                                    </p>
                                    {!isFiltering && collection.permissions.canCreate && (
                                        <Button asChild size="default" className="mt-4 gap-1.5">
                                            <Link href={collection.createUrl}>
                                                <Plus className="h-4 w-4" strokeWidth={2} aria-hidden="true" />
                                                <span>New {collection.singularTitle}</span>
                                            </Link>
                                        </Button>
                                    )}
                                </div>
                            }
                        />
                    </div>

                    {/* Right Quiet Hint Panel (or live `DRAGGING` Path Preview, `frame:zg3jqx80rk`) */}
                    <aside
                        aria-label="Arranging pages guide"
                        className="rounded-lg border border-border bg-surface shadow-sm"
                    >
                        {activeDrag ? (
                            <>
                                <div className="space-y-3 p-4">
                                    <div className="text-[11px] font-medium uppercase tracking-[0.6px] text-ink-muted">
                                        Dragging
                                    </div>
                                    <div className="flex items-center gap-2 text-sm font-semibold text-ink">
                                        <FileText className="h-4 w-4 text-ink-muted" aria-hidden="true" />
                                        <span className="truncate">{activeDrag.activeNode.label}</span>
                                    </div>
                                    <div className="rounded-md border border-border bg-canvas p-3 font-mono text-xs">
                                        <div className="font-sans text-[10.5px] font-medium uppercase tracking-[0.6px] text-ink-muted">
                                            URI after drop
                                        </div>
                                        <div className="mt-1.5 truncate text-ink-muted line-through">
                                            {activeDrag.activeNode.meta.uri}
                                        </div>
                                        <div className="mt-0.5 truncate font-medium text-ink">
                                            <span className="text-signal-strong">→</span>{' '}
                                            {computePageProjectedUri(
                                                activeDrag.activeNode,
                                                activeDrag.projection.parentId,
                                                tree,
                                                routePattern,
                                            )}
                                        </div>
                                    </div>
                                </div>
                                <div className="flex items-center justify-between border-t border-border bg-canvas/50 px-4 py-2.5 text-[11px] text-ink-muted">
                                    <span className="inline-flex items-center gap-1.5">
                                        <Kbd>↵</Kbd>
                                        <span>Release to drop</span>
                                    </span>
                                    <span className="inline-flex items-center gap-1.5">
                                        <Kbd>Esc</Kbd>
                                        <span>Cancel move</span>
                                    </span>
                                </div>
                            </>
                        ) : (
                            <div className="space-y-3 p-4">
                                <div className="text-[11px] font-medium uppercase tracking-[0.6px] text-ink-muted">
                                    Arranging pages
                                </div>
                                <p className="text-[13px] leading-relaxed text-ink-secondary">
                                    Drag to reorder. Moving a page updates its URL and every
                                    child&apos;s.
                                </p>
                                <div className="flex flex-wrap items-center gap-1.5 border-t border-border-row pt-3 text-xs text-ink-muted">
                                    <Kbd>Alt+↑↓</Kbd>
                                    <span>move</span>
                                    <span>·</span>
                                    <Kbd>Alt+→</Kbd>
                                    <span>nest</span>
                                </div>
                            </div>
                        )}
                    </aside>
                </div>
            </div>

            {/* Unsaved Changes Leave Confirmation */}
            <AlertDialog
                open={Boolean(pendingNavUrl)}
                onOpenChange={(open) => {
                    if (!open) setPendingNavUrl(null);
                }}
            >
                <AlertDialogContent>
                    <AlertDialogHeader>
                        <AlertDialogTitle>Leave without saving?</AlertDialogTitle>
                        <AlertDialogDescription>
                            You have unsaved ordering changes to the {collection.title} page tree.
                            Save your new hierarchy or discard it before leaving.
                        </AlertDialogDescription>
                    </AlertDialogHeader>
                    <AlertDialogFooter>
                        <AlertDialogCancel>Keep editing</AlertDialogCancel>
                        <Button
                            type="button"
                            variant="destructive"
                            onClick={() => {
                                const target = pendingNavUrl;
                                setPendingNavUrl(null);
                                if (!target) return;
                                bypassGuardRef.current = true;
                                router.visit(target, {
                                    onFinish: () => {
                                        bypassGuardRef.current = false;
                                    },
                                });
                            }}
                        >
                            Discard changes
                        </Button>
                        <AlertDialogAction
                            onClick={async () => {
                                const target = pendingNavUrl;
                                const ok = await handleSaveTree();
                                if (ok && target) {
                                    setPendingNavUrl(null);
                                    bypassGuardRef.current = true;
                                    router.visit(target, {
                                        onFinish: () => {
                                            bypassGuardRef.current = false;
                                        },
                                    });
                                } else {
                                    setPendingNavUrl(null);
                                }
                            }}
                        >
                            Save &amp; leave
                        </AlertDialogAction>
                    </AlertDialogFooter>
                </AlertDialogContent>
            </AlertDialog>
        </StudioLayout>
    );
}
