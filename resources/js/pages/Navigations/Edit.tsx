import * as React from 'react';
import { Head, router, usePage } from '@inertiajs/react';
import {
    AlertCircle,
    BookOpen,
    Check,
    ChevronDown,
    ChevronsDownUp,
    ChevronsUpDown,
    ExternalLink,
    Eye,
    FileText,
    Folder,
    Globe,
    GripVertical,
    Home,
    Layers,
    Link2,
    ListTree,
    Plus,
    Search,
    Trash2,
} from 'lucide-react';
import { toast } from 'sonner';
import { ulid } from 'ulid';
import { TreeBuilder, type ActiveTreeDragInfo } from '@/components/editor/TreeBuilder';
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
    DropdownMenuItem,
    DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import { Input } from '@/components/ui/input';
import { Kbd } from '@/components/ui/kbd';
import { Label } from '@/components/ui/label';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import { Switch } from '@/components/ui/switch';
import { useSaveScope } from '@/hooks/useHotkeys';
import { StudioLayout } from '@/layouts/StudioLayout';
import { isSafeLinkHref } from '@/lib/aesopCodec';
import { resolveCpPrefixFromDom, sanitizeRelativeCpPrefix } from '@/lib/csrf';
import {
    appendTreeChild,
    findAncestorChain,
    findTreeNode,
    removeTreeItem,
    setAllTreeCollapsed,
    updateTreeItem,
    type TreeItemNode,
} from '@/lib/treeDnd';
import { cn } from '@/lib/utils';
import type {
    ElementSummary,
    NavigationEditPayload,
    NavItemDto,
} from '@/types/blueprint';
import type { SharedPageProps } from '@/types/inertia';

interface NavNodeMeta {
    /** Explicit `id:` from YAML (preserved on save), or `null` when omitted in YAML. */
    persistedId: string | null;
    entryId: string | null;
    url: string | null;
    target: string | null;
    resolvedPath: string;
    isExternal: boolean;
    visible: boolean;
    data: Record<string, unknown>;
}

function collectExplicitNavIds(nodes: readonly NavItemDto[], out: Set<string>): void {
    for (const node of nodes) {
        const trimmed = typeof node.id === 'string' ? node.id.trim() : '';
        if (trimmed) out.add(trimmed);
        collectExplicitNavIds(node.children ?? [], out);
    }
}

function dtoToTreeNodes(nodes: readonly NavItemDto[]): TreeItemNode<NavNodeMeta>[] {
    const usedUiIds = new Set<string>();
    collectExplicitNavIds(nodes, usedUiIds);

    const allocateUiId = (pathPrefix: string): string => {
        let candidate = `nav_ui_${pathPrefix}`;
        let suffix = 1;
        while (usedUiIds.has(candidate)) {
            candidate = `nav_ui_${pathPrefix}_${suffix}`;
            suffix += 1;
        }
        usedUiIds.add(candidate);
        return candidate;
    };

    const assignedExplicit = new Set<string>();
    const mapLevel = (
        levelNodes: readonly NavItemDto[],
        prefix: string,
    ): TreeItemNode<NavNodeMeta>[] =>
        levelNodes.map((node, idx) => {
            const pathPrefix = prefix ? `${prefix}_${idx}` : String(idx);
            const explicitId =
                typeof node.id === 'string' && node.id.trim() ? node.id.trim() : null;
            const uiId =
                explicitId && !assignedExplicit.has(explicitId)
                    ? (assignedExplicit.add(explicitId), explicitId)
                    : allocateUiId(pathPrefix);
            return {
                id: uiId,
                label: node.title,
                collapsed: false,
                meta: {
                    persistedId: explicitId,
                    entryId: node.entryId ?? null,
                    url: node.url ?? null,
                    target: node.target ?? null,
                    resolvedPath: node.resolvedPath || node.url || '/',
                    isExternal: node.isExternal,
                    visible: node.visible,
                    data: { ...(node.data ?? {}) },
                },
                children: mapLevel(node.children ?? [], pathPrefix),
            };
        });

    return mapLevel(nodes, '');
}

interface WireNavNodePayload {
    id: string | null;
    title: string;
    entryId: string | null;
    url: string | null;
    target: string | null;
    visible: boolean;
    data: Record<string, unknown>;
    children: WireNavNodePayload[];
}

function treeNodesToWire(nodes: readonly TreeItemNode<NavNodeMeta>[]): WireNavNodePayload[] {
    return nodes.map((n) => ({
        id: n.meta.persistedId,
        title: n.label.trim(),
        entryId: n.meta.entryId,
        url: n.meta.url,
        target: n.meta.target,
        visible: n.meta.visible,
        data: n.meta.data,
        children: treeNodesToWire(n.children),
    }));
}

function countTreeItems(nodes: readonly TreeItemNode<NavNodeMeta>[]): number {
    return nodes.reduce((sum, n) => sum + 1 + countTreeItems(n.children), 0);
}

function iconForNavItem(node: TreeItemNode<NavNodeMeta>) {
    const path = node.meta.resolvedPath;
    if (path === '/') return Home;
    if (node.meta.isExternal) return Link2;
    if (node.children.length > 0) {
        return node.label.toLowerCase().includes('doc') ? BookOpen : Folder;
    }
    return FileText;
}

function computeNavProjectedPath(
    node: TreeItemNode<NavNodeMeta>,
    parentId: string | null,
    allNodes: readonly TreeItemNode<NavNodeMeta>[],
): string {
    if (node.meta.isExternal && node.meta.url) return node.meta.url;
    const leafSlug =
        node.meta.resolvedPath.split('/').filter(Boolean).pop() ??
        node.label.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '');
    if (!parentId) {
        return leafSlug ? `/${leafSlug}` : '/';
    }
    const parent = findTreeNode(allNodes, parentId);
    if (!parent) return node.meta.resolvedPath;
    const chain = findAncestorChain(allNodes, parentId) ?? [];
    const parentSegs = [...chain, parent]
        .map((anc) => anc.meta.resolvedPath.split('/').filter(Boolean).pop() ?? '')
        .filter(Boolean);
    return `/${[...parentSegs, leafSlug].filter(Boolean).join('/')}`;
}

/**
 * Hierarchical Navigation Tree Builder page (`T4.9`, Paraframe `frame:x2r5ryqpcs`):
 * - Header: `NAVIGATION`, title + `main.yaml` mono pill, `Max depth` + item count badges,
 *   `+ Add Item`, Coral unsaved dot + `Discard`, and `Save Navigation`.
 * - Two-column workspace: left `TreeBuilder` (`28px` indent, `Collapse all`, `Preview`,
 *   live Coral drop line + `Nest inside "..." · Level N` pill) + right Inspector panel
 *   showing `DRAGGING` + `PATH AFTER DROP` while dragging or editable item fields at rest.
 */
export default function NavigationsEdit({
    navigation,
    tree: initialTreeDto,
    hydratedEntries,
    navigations,
    canEdit,
}: NavigationEditPayload) {
    const page = usePage<SharedPageProps>();
    const cpPrefix = page.props.brand?.cpPrefix
        ? sanitizeRelativeCpPrefix(page.props.brand.cpPrefix)
        : resolveCpPrefixFromDom();
    const [tree, setTree] = React.useState<TreeItemNode<NavNodeMeta>[]>(() =>
        dtoToTreeNodes(initialTreeDto),
    );
    const [entriesById, setEntriesById] = React.useState<Record<string, ElementSummary>>(
        () => hydratedEntries ?? {},
    );
    const [selectedId, setSelectedId] = React.useState<string | null>(
        () => tree[0]?.id ?? null,
    );
    const [activeDrag, setActiveDrag] = React.useState<ActiveTreeDragInfo<NavNodeMeta> | null>(
        null,
    );
    const [previewOpen, setPreviewOpen] = React.useState(false);
    const [saving, setSaving] = React.useState(false);
    const [entryPickerOpen, setEntryPickerOpen] = React.useState(false);
    const [entryQuery, setEntryQuery] = React.useState('');
    const [entrySearchResults, setEntrySearchResults] = React.useState<ElementSummary[]>([]);
    const [pendingNavUrl, setPendingNavUrl] = React.useState<string | null>(null);

    const initialSerializedRef = React.useRef(JSON.stringify(treeNodesToWire(dtoToTreeNodes(initialTreeDto))));
    const lastSigRef = React.useRef(`${navigation.handle}:${navigation.site}:${navigation.etag}`);
    const isOwnSaveRef = React.useRef(false);
    const bypassGuardRef = React.useRef(false);

    // Sync local state when server reloads navigation (e.g. after save or switching nav handle).
    React.useEffect(() => {
        const nextSig = `${navigation.handle}:${navigation.site}:${navigation.etag}`;
        if (nextSig !== lastSigRef.current) {
            lastSigRef.current = nextSig;
            const rebuilt = dtoToTreeNodes(initialTreeDto);
            setTree(rebuilt);
            setEntriesById(hydratedEntries ?? {});
            initialSerializedRef.current = JSON.stringify(treeNodesToWire(rebuilt));
            if (selectedId && !findTreeNode(rebuilt, selectedId)) {
                setSelectedId(rebuilt[0]?.id ?? null);
            }
        }
    }, [hydratedEntries, initialTreeDto, navigation.etag, navigation.handle, navigation.site, selectedId]);

    const currentSerialized = React.useMemo(
        () => JSON.stringify(treeNodesToWire(tree)),
        [tree],
    );
    const isDirty = currentSerialized !== initialSerializedRef.current;

    const totalItems = React.useMemo(() => countTreeItems(tree), [tree]);
    const allCollapsed = React.useMemo(() => {
        let hasParent = false;
        const check = (nodes: readonly TreeItemNode<NavNodeMeta>[]): boolean => {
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

    // Entry picker search for linking a nav item to an internal entry.
    React.useEffect(() => {
        if (!entryPickerOpen) return;
        const controller = new AbortController();
        const params = new URLSearchParams();
        if (entryQuery.trim()) params.set('q', entryQuery.trim());
        params.set('site', navigation.site);

        fetch(`${cpPrefix}/api/relations/entries?${params.toString()}`, {
            credentials: 'same-origin',
            headers: { Accept: 'application/json' },
            signal: controller.signal,
        })
            .then((r) => (r.ok ? r.json() : { items: [] }))
            .then((data: { items?: ElementSummary[] }) => {
                setEntrySearchResults(data.items ?? []);
            })
            .catch(() => {});

        return () => controller.abort();
    }, [cpPrefix, entryPickerOpen, entryQuery, navigation.site]);

    // Unsaved changes navigation guard (`R4.1 §5.4`).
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

    const handleSave = React.useCallback((): Promise<boolean> => {
        if (saving || !canEdit) return Promise.resolve(false);
        const wireTree = treeNodesToWire(tree);

        // Quick client-side check for empty titles or unsafe URLs before hitting server.
        const validateLocal = (nodes: readonly WireNavNodePayload[]): string | null => {
            for (const n of nodes) {
                if (!n.title.trim()) {
                    return 'Every navigation item requires a non-empty title.';
                }
                if (n.url && !isSafeLinkHref(n.url)) {
                    return `Navigation item "${n.title}" has an unsafe URL "${n.url}".`;
                }
                const childErr = validateLocal(n.children);
                if (childErr) return childErr;
            }
            return null;
        };
        const localErr = validateLocal(wireTree);
        if (localErr) {
            toast.error(localErr);
            return Promise.resolve(false);
        }

        return new Promise<boolean>((resolve) => {
            setSaving(true);
            isOwnSaveRef.current = true;
            router.put(
                navigation.saveUrl,
                {
                    title: navigation.title,
                    maxDepth: navigation.maxDepth,
                    site: navigation.site,
                    expectedEtag: navigation.etag || undefined,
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
                        toast.error(first || 'Unable to save navigation.');
                        resolve(false);
                    },
                    onFinish: () => {
                        setSaving(false);
                        isOwnSaveRef.current = false;
                    },
                },
            );
        });
    }, [
        canEdit,
        navigation.etag,
        navigation.maxDepth,
        navigation.saveUrl,
        navigation.site,
        navigation.title,
        saving,
        tree,
    ]);

    useSaveScope({
        scopeId: `nav-editor-${navigation.handle}`,
        priority: 0,
        isDirty,
        isSaving: saving,
        enabled: canEdit,
        onSave: () => {
            void handleSave();
        },
    });

    const handleDiscard = () => {
        const original = dtoToTreeNodes(initialTreeDto);
        setTree(original);
        initialSerializedRef.current = JSON.stringify(treeNodesToWire(original));
        toast('Unsaved navigation changes discarded.');
    };

    const handleAddItem = (parentId: string | null = null) => {
        const newNode: TreeItemNode<NavNodeMeta> = {
            id: ulid(),
            label: 'New Link',
            collapsed: false,
            meta: {
                persistedId: null,
                entryId: null,
                url: '/',
                target: null,
                resolvedPath: '/',
                isExternal: false,
                visible: true,
                data: {},
            },
            children: [],
        };
        setTree((prev) => appendTreeChild(prev, parentId, newNode));
        setSelectedId(newNode.id);
    };

    const handleDeleteNode = (node: TreeItemNode<NavNodeMeta>) => {
        setTree((prev) => removeTreeItem(prev, node.id));
        if (selectedId === node.id) {
            setSelectedId(null);
        }
    };

    const activeNode = activeDrag
        ? activeDrag.activeNode
        : selectedId
          ? findTreeNode(tree, selectedId)
          : null;

    const activeLinkedEntry =
        activeNode?.meta.entryId ? entriesById[activeNode.meta.entryId] ?? null : null;

    const updateSelectedNode = (updater: (node: TreeItemNode<NavNodeMeta>) => TreeItemNode<NavNodeMeta>) => {
        if (!activeNode || activeDrag) return;
        setTree((prev) => updateTreeItem(prev, activeNode.id, updater));
    };

    const activeUrlUnsafe =
        Boolean(activeNode?.meta.url?.trim()) &&
        !isSafeLinkHref(activeNode?.meta.url);

    return (
        <StudioLayout
            activeSection="navigations"
            breadcrumbs={[
                { label: 'Navigations', href: `${cpPrefix}/navigations` },
                { label: navigation.title },
            ]}
            contentClassName="px-4 pb-16 pt-5 lg:px-8 lg:pt-7"
        >
            <Head title={`${navigation.title} · Navigations`} />

            <div className="mx-auto max-w-[1200px] space-y-5">
                {/* Page Header (`frame:x2r5ryqpcs`) */}
                <div className="flex flex-wrap items-start justify-between gap-4">
                    <div className="min-w-0">
                        <div className="text-[11px] font-medium uppercase tracking-[0.7px] text-ink-muted">
                            Navigation
                        </div>
                        <div className="mt-1 flex flex-wrap items-center gap-2.5">
                            {navigations.length > 1 ? (
                                <DropdownMenu>
                                    <DropdownMenuTrigger asChild>
                                        <button
                                            type="button"
                                            className="inline-flex items-center gap-2 text-[26px] font-semibold leading-tight tracking-[-0.02em] text-ink underline-offset-4 transition-colors hover:underline hover:decoration-signal-strong cursor-pointer"
                                        >
                                            <span>{navigation.title}</span>
                                            <ChevronDown className="h-5 w-5 text-ink-muted" aria-hidden="true" />
                                        </button>
                                    </DropdownMenuTrigger>
                                    <DropdownMenuContent align="start" className="w-56">
                                        {navigations.map((navOpt) => (
                                            <DropdownMenuItem
                                                key={navOpt.handle}
                                                onSelect={() => router.visit(navOpt.editUrl)}
                                                className="flex items-center justify-between"
                                            >
                                                <span className="font-medium">{navOpt.title}</span>
                                                <span className="font-mono text-xs text-ink-muted tabular-nums">
                                                    {navOpt.itemCount}
                                                </span>
                                            </DropdownMenuItem>
                                        ))}
                                    </DropdownMenuContent>
                                </DropdownMenu>
                            ) : (
                                <h1 className="text-[26px] font-semibold leading-tight tracking-[-0.02em] text-ink">
                                    {navigation.title}
                                </h1>
                            )}
                            <span className="rounded-sm border border-border bg-subtle px-2 py-0.5 font-mono text-xs text-ink-secondary">
                                {navigation.fileName}
                            </span>
                        </div>

                        <div className="mt-2.5 flex flex-wrap items-center gap-2 text-xs text-ink-muted">
                            <span className="inline-flex items-center gap-1.5 rounded-sm border border-border bg-surface px-2 py-0.5 font-medium text-ink-secondary tabular-nums">
                                <Layers className="h-3 w-3 text-ink-muted" aria-hidden="true" />
                                <span>Max depth: {navigation.maxDepth}</span>
                            </span>
                            <span className="inline-flex items-center gap-1.5 rounded-sm border border-border bg-surface px-2 py-0.5 font-medium text-ink-secondary tabular-nums">
                                <ListTree className="h-3 w-3 text-ink-muted" aria-hidden="true" />
                                <span>
                                    {totalItems} {totalItems === 1 ? 'item' : 'items'}
                                </span>
                            </span>
                            {navigation.updatedLabel && (
                                <span>Edited {navigation.updatedLabel}</span>
                            )}
                        </div>
                    </div>

                    {/* Header Actions (`frame:x2r5ryqpcs`: + Add Item, Coral unsaved dot + Discard, Save Navigation) */}
                    <div className="flex flex-wrap items-center gap-2.5 pt-2">
                        {canEdit && (
                            <Button
                                type="button"
                                variant="secondary"
                                size="default"
                                disabled={saving}
                                onClick={() => handleAddItem(null)}
                                className="gap-1.5"
                            >
                                <Plus className="h-4 w-4" strokeWidth={2} aria-hidden="true" />
                                <span>Add Item</span>
                            </Button>
                        )}

                        {isDirty && (
                            <div className="flex items-center gap-2.5 text-xs">
                                <span className="inline-flex items-center gap-1.5 text-ink-muted">
                                    <span
                                        className="h-1.5 w-1.5 rounded-full bg-signal"
                                        aria-hidden="true"
                                    />
                                    <span>Unsaved changes</span>
                                </span>
                                <button
                                    type="button"
                                    disabled={saving}
                                    onClick={handleDiscard}
                                    className="font-medium text-ink-secondary transition-colors hover:text-ink cursor-pointer"
                                >
                                    Discard
                                </button>
                            </div>
                        )}

                        {canEdit && (
                            <Button
                                type="button"
                                size="default"
                                disabled={saving}
                                onClick={() => void handleSave()}
                                className="gap-1.5"
                            >
                                <Check className="h-4 w-4" strokeWidth={2} aria-hidden="true" />
                                <span>{saving ? 'Saving…' : 'Save Navigation'}</span>
                            </Button>
                        )}
                    </div>
                </div>

                {/* Optional Rendered Menu Preview Strip */}
                {previewOpen && (
                    <div className="rounded-lg border border-border bg-surface px-4 py-3 shadow-sm">
                        <div className="mb-2 text-[11px] font-medium uppercase tracking-[0.6px] text-ink-muted">
                            Rendered Menu Preview
                        </div>
                        <nav aria-label="Navigation preview" className="flex flex-wrap items-center gap-4 text-sm">
                            {tree
                                .filter((item) => item.meta.visible)
                                .map((item) => (
                                    <div key={item.id} className="inline-flex items-center gap-1 text-ink">
                                        <span className="font-medium">{item.label}</span>
                                        {item.children.filter((c) => c.meta.visible).length > 0 && (
                                            <span className="font-mono text-[11px] text-ink-muted">
                                                ({item.children.filter((c) => c.meta.visible).length})
                                            </span>
                                        )}
                                    </div>
                                ))}
                        </nav>
                    </div>
                )}

                {/* Two-Column Builder + Inspector (`frame:x2r5ryqpcs`) */}
                <div className="grid grid-cols-1 items-start gap-5 lg:grid-cols-[minmax(0,1fr)_320px]">
                    {/* Left Structure Card */}
                    <div className="overflow-hidden rounded-lg border border-border bg-surface shadow-sm">
                        <div className="flex flex-wrap items-center justify-between gap-2 border-b border-border px-4 py-3">
                            <div className="flex flex-wrap items-baseline gap-2">
                                <h2 className="text-sm font-semibold text-ink">Structure</h2>
                                <span className="text-xs text-ink-muted">
                                    Drag to reorder · drop onto an item to nest
                                </span>
                            </div>

                            <div className="flex items-center gap-1">
                                {totalItems > 0 && (
                                    <Button
                                        type="button"
                                        variant="ghost"
                                        size="sm"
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
                                <Button
                                    type="button"
                                    variant={previewOpen ? 'secondary' : 'ghost'}
                                    size="sm"
                                    onClick={() => setPreviewOpen((p) => !p)}
                                    className="h-7 gap-1.5 px-2 text-xs text-ink-secondary"
                                >
                                    <Eye className="h-3.5 w-3.5" aria-hidden="true" />
                                    <span>Preview</span>
                                </Button>
                            </div>
                        </div>

                        <TreeBuilder<NavNodeMeta>
                            items={tree}
                            onChange={setTree}
                            maxDepth={navigation.maxDepth}
                            ariaLabel={`${navigation.title} hierarchy`}
                            disabled={!canEdit || saving}
                            selectedId={selectedId}
                            onSelectId={setSelectedId}
                            onDragProjectionChange={setActiveDrag}
                            onAddChild={canEdit ? (parent) => handleAddItem(parent.id) : undefined}
                            onDeleteItem={canEdit ? handleDeleteNode : undefined}
                            columnHeader={
                                totalItems > 0 ? (
                                    <div className="flex items-center justify-between border-b border-border-row bg-canvas/50 pl-[60px] pr-12 py-2 text-[11px] font-medium uppercase tracking-[0.6px] text-ink-muted">
                                        <span>Item</span>
                                        <span>Resolved path</span>
                                    </div>
                                ) : undefined
                            }
                            renderRowContent={(item, { isDropTargetParent }) => {
                                const Icon = iconForNavItem(item.node);
                                const hidden = !item.node.meta.visible;
                                return (
                                    <>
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
                                        <span
                                            className={cn(
                                                'truncate font-medium',
                                                hidden
                                                    ? 'text-ink-muted line-through'
                                                    : 'text-ink',
                                            )}
                                        >
                                            {item.node.label}
                                        </span>
                                        {isDropTargetParent && (
                                            <span className="shrink-0 rounded-sm bg-subtle px-1.5 py-0.5 text-[11px] font-medium text-ink-secondary">
                                                Drop target
                                            </span>
                                        )}
                                        <span className="ml-auto inline-flex max-w-[240px] shrink-0 items-center gap-1 truncate font-mono text-xs text-ink-muted">
                                            <span className="truncate">
                                                {item.node.meta.resolvedPath}
                                            </span>
                                            {item.node.meta.isExternal && (
                                                <ExternalLink
                                                    className="h-3 w-3 shrink-0"
                                                    aria-label="External link"
                                                />
                                            )}
                                        </span>
                                    </>
                                );
                            }}
                            renderDragOverlay={(node, projection) => {
                                const Icon = iconForNavItem(node);
                                const nextPath = projection
                                    ? computeNavProjectedPath(node, projection.parentId, tree)
                                    : node.meta.resolvedPath;
                                return (
                                    <div className="flex w-[340px] items-center justify-between gap-3 rounded-lg border-2 border-signal-strong bg-surface px-3 py-2 text-[13.5px] shadow-md">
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
                                            {nextPath}
                                        </span>
                                    </div>
                                );
                            }}
                            emptyState={
                                <div className="flex flex-col items-center justify-center px-6 py-16 text-center">
                                    <div className="grid h-11 w-11 place-items-center rounded-md border border-border bg-subtle text-ink-muted">
                                        <ListTree className="h-5 w-5" strokeWidth={1.75} aria-hidden="true" />
                                    </div>
                                    <p className="mt-4 text-sm text-ink-secondary">
                                        This navigation has no items yet.
                                    </p>
                                    {canEdit && (
                                        <Button
                                            type="button"
                                            size="default"
                                            onClick={() => handleAddItem(null)}
                                            className="mt-4 gap-1.5"
                                        >
                                            <Plus className="h-4 w-4" strokeWidth={2} aria-hidden="true" />
                                            <span>Add Item</span>
                                        </Button>
                                    )}
                                </div>
                            }
                        />
                    </div>

                    {/* Right Side Inspector / Active Drag Card (`frame:x2r5ryqpcs`) */}
                    <aside
                        aria-label="Navigation item details"
                        className="rounded-lg border border-border bg-surface shadow-sm"
                    >
                        {activeNode ? (
                            <>
                                <div className="space-y-4 p-4">
                                    <div>
                                        <div className="text-[11px] font-medium uppercase tracking-[0.6px] text-ink-muted">
                                            {activeDrag ? 'Dragging' : 'Selected item'}
                                        </div>
                                        <div className="mt-1.5 flex items-center gap-2">
                                            {(() => {
                                                const Icon = iconForNavItem(activeNode);
                                                return (
                                                    <Icon
                                                        className="h-4 w-4 shrink-0 text-ink-muted"
                                                        aria-hidden="true"
                                                    />
                                                );
                                            })()}
                                            <span className="truncate text-base font-semibold text-ink">
                                                {activeNode.label}
                                            </span>
                                        </div>
                                    </div>

                                    {activeDrag && (
                                        <div className="rounded-md border border-border bg-canvas p-3 font-mono text-xs">
                                            <div className="text-[10.5px] font-medium uppercase tracking-[0.6px] text-ink-muted font-sans">
                                                Path after drop
                                            </div>
                                            <div className="mt-1.5 truncate text-ink-muted line-through">
                                                {activeNode.meta.resolvedPath}
                                            </div>
                                            <div className="mt-0.5 truncate font-medium text-ink">
                                                <span className="text-signal-strong">→</span>{' '}
                                                {computeNavProjectedPath(
                                                    activeNode,
                                                    activeDrag.projection.parentId,
                                                    tree,
                                                )}
                                            </div>
                                        </div>
                                    )}

                                    <div className="space-y-1.5">
                                        <Label htmlFor="nav-item-title">Title</Label>
                                        <Input
                                            id="nav-item-title"
                                            value={activeNode.label}
                                            disabled={!canEdit || saving || Boolean(activeDrag)}
                                            onChange={(e) => {
                                                const nextTitle = e.target.value;
                                                updateSelectedNode((n) => ({
                                                    ...n,
                                                    label: nextTitle,
                                                }));
                                            }}
                                        />
                                    </div>

                                    {/* Linked Entry Picker */}
                                    <div className="space-y-1.5">
                                        <div className="flex items-center justify-between">
                                            <Label>Linked entry</Label>
                                            {activeNode.meta.entryId && canEdit && !activeDrag && (
                                                <button
                                                    type="button"
                                                    onClick={() =>
                                                        updateSelectedNode((n) => ({
                                                            ...n,
                                                            meta: {
                                                                ...n.meta,
                                                                entryId: null,
                                                                url: n.meta.url || '/',
                                                            },
                                                        }))
                                                    }
                                                    className="text-xs text-ink-muted hover:text-ink cursor-pointer"
                                                >
                                                    Unlink
                                                </button>
                                            )}
                                        </div>

                                        <Popover
                                            open={entryPickerOpen}
                                            onOpenChange={setEntryPickerOpen}
                                        >
                                            <PopoverTrigger asChild>
                                                <button
                                                    type="button"
                                                    disabled={!canEdit || saving || Boolean(activeDrag)}
                                                    className="flex h-9 w-full items-center justify-between gap-2 rounded-sm border border-border bg-subtle/60 px-2.5 text-left text-[13px] text-ink transition-colors hover:bg-subtle cursor-pointer disabled:opacity-60"
                                                >
                                                    <span className="flex min-w-0 items-center gap-2">
                                                        <FileText
                                                            className="h-3.5 w-3.5 shrink-0 text-ink-muted"
                                                            aria-hidden="true"
                                                        />
                                                        <span className="truncate font-medium">
                                                            {activeLinkedEntry?.title ??
                                                                activeNode.meta.entryId ??
                                                                'Choose entry…'}
                                                        </span>
                                                    </span>
                                                    {activeLinkedEntry && (
                                                        <span className="shrink-0 font-mono text-[11px] text-ink-muted">
                                                            {activeLinkedEntry.collection}
                                                        </span>
                                                    )}
                                                </button>
                                            </PopoverTrigger>
                                            <PopoverContent align="end" className="w-[300px] p-2">
                                                <div className="relative mb-2">
                                                    <Search
                                                        className="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-ink-muted"
                                                        aria-hidden="true"
                                                    />
                                                    <Input
                                                        value={entryQuery}
                                                        onChange={(e) => setEntryQuery(e.target.value)}
                                                        placeholder="Search entries…"
                                                        className="h-8 pl-8 text-xs"
                                                    />
                                                </div>
                                                <div className="max-h-52 space-y-0.5 overflow-y-auto">
                                                    {entrySearchResults.length === 0 ? (
                                                        <div className="py-4 text-center text-xs text-ink-muted">
                                                            No matching entries.
                                                        </div>
                                                    ) : (
                                                        entrySearchResults.map((entry) => (
                                                            <button
                                                                key={entry.id}
                                                                type="button"
                                                                onClick={() => {
                                                                    setEntriesById((prev) => ({
                                                                        ...prev,
                                                                        [entry.id]: entry,
                                                                    }));
                                                                    const uri = entry.uri || `/${entry.slug}`;
                                                                    updateSelectedNode((n) => ({
                                                                        ...n,
                                                                        label:
                                                                            n.label === 'New Link'
                                                                                ? entry.title
                                                                                : n.label,
                                                                        meta: {
                                                                            ...n.meta,
                                                                            entryId: entry.id,
                                                                            url: null,
                                                                            resolvedPath: uri,
                                                                            isExternal: false,
                                                                        },
                                                                    }));
                                                                    setEntryPickerOpen(false);
                                                                }}
                                                                className="flex w-full items-center justify-between gap-2 rounded-sm px-2 py-1.5 text-left text-xs hover:bg-subtle cursor-pointer"
                                                            >
                                                                <span className="truncate font-medium text-ink">
                                                                    {entry.title}
                                                                </span>
                                                                <span className="shrink-0 font-mono text-[10.5px] text-ink-muted">
                                                                    {entry.uri || `/${entry.slug}`}
                                                                </span>
                                                            </button>
                                                        ))
                                                    )}
                                                </div>
                                            </PopoverContent>
                                        </Popover>
                                        <p className="text-[11px] leading-snug text-ink-muted">
                                            {activeNode.meta.entryId
                                                ? "Path resolves from the entry's slug and its parent."
                                                : 'Link an entry or enter a custom relative/external URL below.'}
                                        </p>
                                    </div>

                                    {/* Custom URL / Resolved Slug */}
                                    <div className="space-y-1.5">
                                        <Label htmlFor="nav-item-url">
                                            {activeNode.meta.entryId ? 'Resolved path' : 'URL'}
                                        </Label>
                                        <div className="relative">
                                            <Globe
                                                className="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-ink-muted"
                                                aria-hidden="true"
                                            />
                                            <Input
                                                id="nav-item-url"
                                                value={
                                                    activeNode.meta.entryId
                                                        ? activeNode.meta.resolvedPath
                                                        : (activeNode.meta.url ?? '')
                                                }
                                                disabled={
                                                    !canEdit ||
                                                    saving ||
                                                    Boolean(activeDrag) ||
                                                    Boolean(activeNode.meta.entryId)
                                                }
                                                onChange={(e) => {
                                                    const nextUrl = e.target.value;
                                                    const isExt = /^https?:\/\//i.test(nextUrl.trim());
                                                    updateSelectedNode((n) => ({
                                                        ...n,
                                                        meta: {
                                                            ...n.meta,
                                                            url: nextUrl,
                                                            resolvedPath: nextUrl.trim() || '/',
                                                            isExternal: isExt,
                                                        },
                                                    }));
                                                }}
                                                placeholder="/pricing or https://…"
                                                aria-invalid={activeUrlUnsafe}
                                                className="pl-8 font-mono text-xs"
                                            />
                                        </div>
                                        {activeUrlUnsafe && (
                                            <p
                                                role="alert"
                                                className="flex items-center gap-1 text-[11px] font-medium text-danger"
                                            >
                                                <AlertCircle className="h-3 w-3 shrink-0" aria-hidden="true" />
                                                <span>
                                                    URL must start with https://, http://, mailto:, tel:, /, or #.
                                                </span>
                                            </p>
                                        )}
                                    </div>

                                    {/* Switches (`frame:x2r5ryqpcs`: Show in navigation, Open in new tab) */}
                                    <div className="space-y-3 border-t border-border-row pt-3">
                                        <div className="flex items-center justify-between gap-2">
                                            <Label htmlFor="nav-item-visible" className="cursor-pointer">
                                                Show in navigation
                                            </Label>
                                            <Switch
                                                id="nav-item-visible"
                                                checked={activeNode.meta.visible}
                                                disabled={!canEdit || saving || Boolean(activeDrag)}
                                                onCheckedChange={(checked) =>
                                                    updateSelectedNode((n) => ({
                                                        ...n,
                                                        meta: { ...n.meta, visible: Boolean(checked) },
                                                    }))
                                                }
                                            />
                                        </div>

                                        <div className="flex items-center justify-between gap-2">
                                            <Label htmlFor="nav-item-new-tab" className="cursor-pointer">
                                                Open in new tab
                                            </Label>
                                            <Switch
                                                id="nav-item-new-tab"
                                                checked={activeNode.meta.target === '_blank'}
                                                disabled={!canEdit || saving || Boolean(activeDrag)}
                                                onCheckedChange={(checked) =>
                                                    updateSelectedNode((n) => ({
                                                        ...n,
                                                        meta: {
                                                            ...n.meta,
                                                            target: checked ? '_blank' : null,
                                                        },
                                                    }))
                                                }
                                            />
                                        </div>
                                    </div>

                                    {canEdit && !activeDrag && (
                                        <div className="border-t border-border-row pt-3">
                                            <Button
                                                type="button"
                                                variant="ghost"
                                                size="sm"
                                                onClick={() => handleDeleteNode(activeNode)}
                                                className="w-full justify-start gap-2 text-danger hover:bg-danger-soft hover:text-danger"
                                            >
                                                <Trash2 className="h-3.5 w-3.5" aria-hidden="true" />
                                                <span>Remove item</span>
                                            </Button>
                                        </div>
                                    )}
                                </div>

                                <div className="flex items-center justify-between border-t border-border bg-canvas/50 px-4 py-2.5 text-[11px] text-ink-muted">
                                    {activeDrag ? (
                                        <>
                                            <span className="inline-flex items-center gap-1.5">
                                                <Kbd>↵</Kbd>
                                                <span>Release to drop</span>
                                            </span>
                                            <span className="inline-flex items-center gap-1.5">
                                                <Kbd>Esc</Kbd>
                                                <span>Cancel move</span>
                                            </span>
                                        </>
                                    ) : (
                                        <span className="inline-flex items-center gap-1.5">
                                            <Kbd>Alt+↑↓</Kbd>
                                            <span>move</span>
                                            <span>·</span>
                                            <Kbd>Alt+→</Kbd>
                                            <span>nest</span>
                                        </span>
                                    )}
                                </div>
                            </>
                        ) : (
                            <div className="space-y-3 p-4">
                                <div className="text-[11px] font-medium uppercase tracking-[0.6px] text-ink-muted">
                                    Arranging navigation
                                </div>
                                <p className="text-[13px] leading-relaxed text-ink-secondary">
                                    Drag to reorder or drop onto an item to nest. Select any item to
                                    edit its label, linked entry, or URL.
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

            {/* Unsaved Changes Leave Confirmation (`480px`, `12px` radius, dimmed backdrop, no blur) */}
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
                            You have unsaved changes to{' '}
                            <code className="font-mono text-xs text-ink">
                                {navigation.sourcePath}
                            </code>
                            . Save your navigation changes or discard them before leaving.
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
                                const ok = await handleSave();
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
