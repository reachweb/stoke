import * as React from 'react';
import { Head, Link, router, usePage } from '@inertiajs/react';
import type { ColumnVisibilityState, RowSelectionState } from '@tanstack/react-table';
import {
    ArrowUpDown,
    ChevronDown,
    CircleDot,
    Copy,
    FileText,
    Globe2,
    Languages,
    LayoutTemplate,
    Link2,
    ListTree,
    Loader2,
    Mail,
    MoreHorizontal,
    Pencil,
    Plus,
    Search,
    Send,
    SlidersHorizontal,
    Table2,
    Trash2,
    X,
} from 'lucide-react';
import { AiIcon } from '@/components/icons/AiIcon';
import { toast } from 'sonner';
import {
    DataTable,
    DataTableColumnsMenu,
    type StudioColumnDef,
} from '@/components/studio/DataTable';
import { McpBadge, StatusChip } from '@/components/studio/StatusChip';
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
import { Checkbox } from '@/components/ui/checkbox';
import {
    DropdownMenu,
    DropdownMenuContent,
    DropdownMenuItem,
    DropdownMenuRadioGroup,
    DropdownMenuRadioItem,
    DropdownMenuSeparator,
    DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import { Kbd } from '@/components/ui/kbd';
import { StudioLayout } from '@/layouts/StudioLayout';
import { copyTextToClipboard } from '@/lib/clipboard';
import {
    buildJsonHeaders,
    cpFetch,
    resolveCpPrefixFromDom,
    sanitizeRelativeCpPrefix,
} from '@/lib/csrf';
import {
    buildFillSeoMcpPrompt,
    buildTranslateLocalesMcpPrompt,
    resolveSiteDisplayUrl,
} from '@/lib/mcpPrompts';
import { cn } from '@/lib/utils';
import type {
    CollectionEntryRow,
    CollectionFilters,
    CollectionMeta,
    EntryBacklink,
    PaginatedEntries,
} from '@/types/blueprint';
import type { SharedPageProps } from '@/types/inertia';

export interface EntriesIndexProps {
    collection: CollectionMeta;
    entries: PaginatedEntries;
    filters: CollectionFilters;
    totalInCollection: number;
}

const STATUS_OPTIONS = [
    { value: 'all', label: 'All' },
    { value: 'published', label: 'Published' },
    { value: 'draft', label: 'Draft' },
    { value: 'in_review', label: 'In Review' },
    { value: 'scheduled', label: 'Scheduled' },
    { value: 'archived', label: 'Archived' },
] as const;

const SORT_OPTIONS = [
    { value: 'updated_at:desc', column: 'updated_at', dir: 'desc' as const, label: 'Last updated' },
    { value: 'title:asc', column: 'title', dir: 'asc' as const, label: 'Title A–Z' },
    { value: 'published_at:desc', column: 'published_at', dir: 'desc' as const, label: 'Publish date' },
    { value: 'status:asc', column: 'status', dir: 'asc' as const, label: 'Status' },
] as const;

function statusDisplayLabel(value: string): string {
    return STATUS_OPTIONS.find((opt) => opt.value === value)?.label ?? 'All';
}

function sortDisplayLabel(sort: string, dir: string): string {
    const exact = SORT_OPTIONS.find((opt) => opt.column === sort && opt.dir === dir);
    if (exact) return exact.label;
    if (sort === 'title') return 'Title';
    if (sort === 'published_at') return 'Publish date';
    if (sort === 'status') return 'Status';
    return 'Last updated';
}

/**
 * Collection Entries Index page (`T4.5`), translating Paraframe frames:
 * `frame:h1pbrhercc` (light, 2 selected + bulk bar), `frame:0xc39yyjq9` (dark),
 * `frame:t4xyd8cb6u` (no results), `frame:nxjwh9dlsu` (empty collection),
 * `frame:vlfusm5nsn` (delete confirm with backlinks), and `frame:mnb9dpq99o` (mobile stacked rows).
 */
export default function EntriesIndex({
    collection,
    entries,
    filters,
    totalInCollection,
}: EntriesIndexProps) {
    const page = usePage<SharedPageProps>();
    const cpPrefix = page.props.brand?.cpPrefix
        ? sanitizeRelativeCpPrefix(page.props.brand.cpPrefix)
        : resolveCpPrefixFromDom();
    const [searchText, setSearchText] = React.useState(filters.q);
    const [rowSelection, setRowSelection] = React.useState<RowSelectionState>({});
    const [columnVisibility, setColumnVisibility] = React.useState<ColumnVisibilityState>({});
    const [bulkPending, setBulkPending] = React.useState(false);
    const [bulkAiBusy, setBulkAiBusy] = React.useState(false);
    const mountedRef = React.useRef(true);

    React.useEffect(() => {
        mountedRef.current = true;
        return () => {
            mountedRef.current = false;
        };
    }, []);

    const aiTextReady = Boolean(page.props.ai?.enabled && page.props.ai?.capabilities?.text);
    const isMultiSite =
        collection.sites.length > 0
            ? collection.sites.length > 1
            : (page.props.sites?.length ?? 0) > 1;

    // Delete confirmation state (`frame:vlfusm5nsn`)
    const [deleteTargets, setDeleteTargets] = React.useState<CollectionEntryRow[]>([]);
    const [removeLinks, setRemoveLinks] = React.useState(false);

    React.useEffect(() => {
        setSearchText(filters.q);
    }, [filters.q]);

    // Clear row selection whenever the entry list changes (page/filter/mutation).
    const entryIdsKey = entries.items.map((e) => e.id).join(',');
    React.useEffect(() => {
        setRowSelection({});
    }, [entryIdsKey]);

    const applyFilters = React.useCallback(
        (patch: Partial<CollectionFilters>) => {
            const next: CollectionFilters = {
                ...filters,
                ...patch,
                page: patch.page ?? 1,
            };
            const params: Record<string, string | number> = {};
            if (next.q.trim()) params.q = next.q.trim();
            if (next.status && next.status !== 'all') params.status = next.status;
            if (next.blueprint && next.blueprint !== 'all') params.blueprint = next.blueprint;
            if (next.site) params.site = next.site;
            if (next.sort) params.sort = next.sort;
            if (next.dir) params.dir = next.dir;
            if (next.page > 1) params.page = next.page;

            router.get(collection.indexUrl, params, {
                only: ['entries', 'filters'],
                preserveState: true,
                preserveScroll: true,
                replace: true,
            });
        },
        [collection.indexUrl, filters],
    );

    // Debounced search query partial reload.
    const searchMountedRef = React.useRef(false);
    React.useEffect(() => {
        if (!searchMountedRef.current) {
            searchMountedRef.current = true;
            return;
        }
        if (searchText === filters.q) return;
        const timer = setTimeout(() => {
            applyFilters({ q: searchText, page: 1 });
        }, 200);
        return () => clearTimeout(timer);
    }, [searchText, filters.q, applyFilters]);

    const hasActiveFilters =
        Boolean(filters.q.trim()) ||
        (Boolean(filters.status) && filters.status !== 'all') ||
        (Boolean(filters.blueprint) && filters.blueprint !== 'all');

    const clearAllFilters = React.useCallback(() => {
        setSearchText('');
        applyFilters({ q: '', status: 'all', blueprint: 'all', page: 1 });
    }, [applyFilters]);

    const openCommandPalette = React.useCallback(() => {
        window.dispatchEvent(
            new KeyboardEvent('keydown', { key: 'k', metaKey: true, bubbles: true }),
        );
    }, []);

    const executeBulkAction = React.useCallback(
        (
            action: 'publish' | 'draft' | 'delete',
            targets: CollectionEntryRow[],
            opts: { force?: boolean; removeLinks?: boolean } = {},
        ) => {
            if (targets.length === 0 || bulkPending) return;
            setBulkPending(true);
            router.post(
                collection.bulkUrl,
                {
                    action,
                    ids: targets.map((t) => t.id),
                    site: filters.site,
                    force: opts.force ?? false,
                    removeLinks: opts.removeLinks ?? false,
                },
                {
                    preserveScroll: true,
                    onFinish: () => {
                        setBulkPending(false);
                        setRowSelection({});
                        setDeleteTargets([]);
                        setRemoveLinks(false);
                    },
                },
            );
        },
        [bulkPending, collection.bulkUrl, filters.site],
    );

    const openDeleteConfirm = React.useCallback((targets: CollectionEntryRow[]) => {
        setRemoveLinks(false);
        setDeleteTargets(targets);
    }, []);

    const executeBulkAiSeo = React.useCallback(
        async (targets: CollectionEntryRow[]) => {
            if (targets.length === 0 || bulkAiBusy || !collection.permissions.canEdit) return;
            setBulkAiBusy(true);
            try {
                const resp = await cpFetch(
                    `${cpPrefix}/api/ai/entries/${encodeURIComponent(collection.handle)}/seo/bulk`,
                    {
                        method: 'POST',
                        credentials: 'same-origin',
                        headers: buildJsonHeaders(),
                        body: JSON.stringify({
                            entryIds: targets.map((t) => t.id),
                            ...(filters.site ? { site: filters.site } : {}),
                        }),
                    },
                    { cpPrefix },
                );
                if (!mountedRef.current) return;
                const body = (await resp.json().catch(() => ({}))) as {
                    ok?: boolean;
                    workflowRunId?: string;
                    alreadyRunning?: boolean;
                    totalCount?: number;
                    status?: 'queued' | 'empty' | string;
                    inboxUrl?: string;
                    message?: string;
                };
                if (!resp.ok || !body.ok) {
                    toast.error(body.message || `Could not queue SEO metadata (${resp.status}).`);
                    return;
                }
                const inboxUrl = body.inboxUrl || `${cpPrefix}/ai-inbox?tab=seo`;
                const action = {
                    label: 'Open Inbox',
                    onClick: () => router.visit(inboxUrl),
                };
                if (body.status === 'empty' || body.totalCount === 0) {
                    toast(body.message || 'No entries missing SEO metadata found in selection.');
                } else if (body.alreadyRunning) {
                    toast(
                        body.message ||
                            'A bulk SEO metadata batch for these entries is already running.',
                        { action },
                    );
                } else {
                    const count = body.totalCount ?? targets.length;
                    toast.success(
                        body.message ||
                            `Queued SEO metadata generation for ${count} ${count === 1 ? 'entry' : 'entries'}.`,
                        { action },
                    );
                }
                setRowSelection({});
                router.reload({ only: ['aiPendingCount'] });
            } catch {
                if (mountedRef.current) {
                    toast.error('Network error while queueing bulk SEO metadata.');
                }
            } finally {
                if (mountedRef.current) {
                    setBulkAiBusy(false);
                }
            }
        },
        [bulkAiBusy, collection.handle, collection.permissions.canEdit, cpPrefix, filters.site],
    );

    const executeBulkAiTranslate = React.useCallback(
        async (targets: CollectionEntryRow[]) => {
            if (targets.length === 0 || bulkAiBusy || !collection.permissions.canEdit) return;
            setBulkAiBusy(true);
            try {
                const resp = await cpFetch(
                    `${cpPrefix}/api/ai/entries/${encodeURIComponent(collection.handle)}/translate/bulk`,
                    {
                        method: 'POST',
                        credentials: 'same-origin',
                        headers: buildJsonHeaders(),
                        body: JSON.stringify({
                            entryIds: targets.map((t) => t.id),
                        }),
                    },
                    { cpPrefix },
                );
                if (!mountedRef.current) return;
                const body = (await resp.json().catch(() => ({}))) as {
                    ok?: boolean;
                    queuedCount?: number;
                    alreadyRunningCount?: number;
                    skippedCount?: number;
                    failedCount?: number;
                    inboxUrl?: string;
                    message?: string;
                };
                if (!resp.ok || !body.ok) {
                    toast.error(body.message || `Could not queue locale drafts (${resp.status}).`);
                    return;
                }
                const inboxUrl = body.inboxUrl || `${cpPrefix}/ai-inbox?tab=drafts`;
                const action = {
                    label: 'Open Inbox',
                    onClick: () => router.visit(inboxUrl),
                };
                const queued = body.queuedCount ?? 0;
                const alreadyRunning = body.alreadyRunningCount ?? 0;
                const failed = body.failedCount ?? 0;
                if (queued > 0) {
                    toast.success(
                        body.message ||
                            `Queued ${queued} locale ${queued === 1 ? 'draft' : 'drafts'} in AI / MCP Inbox.`,
                        { action },
                    );
                } else if (alreadyRunning > 0) {
                    toast(
                        body.message ||
                            `${alreadyRunning} locale ${alreadyRunning === 1 ? 'translation is' : 'translations are'} already running.`,
                        { action },
                    );
                } else if (failed > 0) {
                    toast.error(
                        body.message || `Could not queue locale drafts (${failed} failed).`,
                    );
                } else {
                    toast(
                        body.message ||
                            'Selected entries already have drafts or translations for configured locales.',
                    );
                }
                setRowSelection({});
                router.reload({ only: ['aiPendingCount'] });
            } catch {
                if (mountedRef.current) {
                    toast.error('Network error while queueing bulk translations.');
                }
            } finally {
                if (mountedRef.current) {
                    setBulkAiBusy(false);
                }
            }
        },
        [bulkAiBusy, collection.handle, collection.permissions.canEdit, cpPrefix],
    );

    const handleCopyBulkSeoPrompt = React.useCallback(
        async (targets: CollectionEntryRow[]) => {
            if (targets.length === 0) return;
            const selectedSite =
                page.props.sites?.find((s) => s.handle === filters.site) ?? page.props.activeSite;
            const prompt = buildFillSeoMcpPrompt({
                brandName: page.props.brand?.name || selectedSite?.name,
                siteUrl: resolveSiteDisplayUrl(selectedSite),
                collection: collection.handle,
                entryId: targets.length === 1 ? targets[0].id : undefined,
                entryIds: targets.length > 1 ? targets.map((t) => t.id) : undefined,
                site: filters.site || undefined,
            });
            const copied = await copyTextToClipboard(prompt);
            if (copied) {
                toast.success('Copied SEO MCP prompt to clipboard.');
            } else {
                toast.error('Could not copy MCP prompt.');
            }
        },
        [
            collection.handle,
            filters.site,
            page.props.activeSite,
            page.props.brand?.name,
            page.props.sites,
        ],
    );

    const handleCopyBulkTranslatePrompt = React.useCallback(
        async (targets: CollectionEntryRow[]) => {
            if (targets.length === 0) return;
            const selectedSite =
                page.props.sites?.find((s) => s.handle === filters.site) ?? page.props.activeSite;
            const sourceSite = filters.site || page.props.activeSite?.handle || undefined;
            const availableSites =
                collection.sites.length > 0
                    ? collection.sites.map((s) => s.handle)
                    : (page.props.sites ?? []).map((s) => s.handle);
            const targetSites = availableSites.filter((handle) => handle !== sourceSite);
            const prompt = buildTranslateLocalesMcpPrompt({
                brandName: page.props.brand?.name || selectedSite?.name,
                siteUrl: resolveSiteDisplayUrl(selectedSite),
                collection: collection.handle,
                entryId: targets.length === 1 ? targets[0].id : undefined,
                entryIds: targets.length > 1 ? targets.map((t) => t.id) : undefined,
                sourceSite,
                targetSites,
            });
            const copied = await copyTextToClipboard(prompt);
            if (copied) {
                toast.success('Copied translation MCP prompt to clipboard.');
            } else {
                toast.error('Could not copy MCP prompt.');
            }
        },
        [
            collection.handle,
            collection.sites,
            filters.site,
            page.props.activeSite,
            page.props.brand?.name,
            page.props.sites,
        ],
    );

    // Aggregate deduplicated external backlinks across selected delete targets.
    const aggregatedBacklinks = React.useMemo<EntryBacklink[]>(() => {
        if (deleteTargets.length === 0) return [];
        const deletingIds = new Set(deleteTargets.map((t) => t.id));
        const seen = new Set<string>();
        const out: EntryBacklink[] = [];
        for (const target of deleteTargets) {
            for (const link of target.backlinks) {
                if (deletingIds.has(link.entryId)) continue;
                const key = `${link.entryId}:${link.field}`;
                if (!seen.has(key)) {
                    seen.add(key);
                    out.push(link);
                }
            }
        }
        return out;
    }, [deleteTargets]);

    const activeSiteOption =
        collection.sites.find((s) => s.handle === filters.site) ?? collection.sites[0];
    const activeBlueprintOption = collection.blueprints.find(
        (b) => b.key === filters.blueprint || b.handle === filters.blueprint,
    );

    const columns = React.useMemo<StudioColumnDef<CollectionEntryRow, unknown>[]>(
        () => [
            {
                id: 'title',
                accessorKey: 'title',
                header: 'Title',
                enableHiding: false,
                cell: ({ row }) => {
                    const item = row.original;
                    return (
                        <div className="flex min-w-0 max-w-[300px] items-baseline gap-2 xl:max-w-[360px] 2xl:max-w-[460px]">
                            <Link
                                href={item.editUrl}
                                onClick={(e) => e.stopPropagation()}
                                className="min-w-0 truncate font-medium text-ink underline-offset-2 transition-colors hover:underline hover:decoration-signal-strong"
                            >
                                {item.title}
                            </Link>
                            <span className="hidden max-w-[140px] shrink-0 truncate font-mono text-xs text-ink-muted 2xl:inline">
                                {item.uri ?? `/${item.slug}`}
                            </span>
                        </div>
                    );
                },
            },
            {
                id: 'status',
                accessorKey: 'status',
                header: 'Status',
                cell: ({ row }) => <StatusChip status={row.original.status} />,
            },
            {
                id: 'origin',
                accessorKey: 'origin',
                header: 'Origin',
                cell: ({ row }) => {
                    const item = row.original;
                    if (item.origin === 'mcp') {
                        return <McpBadge label={item.originLabel || 'MCP Draft'} />;
                    }
                    return <span className="text-[13px] text-ink-muted">{item.originLabel}</span>;
                },
            },
            {
                id: 'author',
                accessorKey: 'authorName',
                header: 'Author',
                cell: ({ row }) => {
                    const item = row.original;
                    return (
                        <div className="flex items-center gap-2 whitespace-nowrap">
                            <span
                                className="grid h-5 w-5 shrink-0 place-items-center rounded-full border border-border bg-subtle text-[10px] font-semibold text-ink-secondary"
                                aria-hidden="true"
                            >
                                {item.authorInitials}
                            </span>
                            <span className="truncate text-[13px] text-ink-secondary">
                                {item.authorName}
                            </span>
                        </div>
                    );
                },
            },
            {
                id: 'updated_at',
                accessorKey: 'updatedLabel',
                header: 'Updated',
                cell: ({ row }) => {
                    const item = row.original;
                    return (
                        <div className="flex items-center justify-end gap-2">
                            <span className="font-mono text-xs text-ink-muted tabular-nums whitespace-nowrap">
                                {item.updatedLabel}
                            </span>
                            <div onClick={(e) => e.stopPropagation()}>
                                <DropdownMenu>
                                    <DropdownMenuTrigger asChild>
                                        <button
                                            type="button"
                                            aria-label={`Actions for ${item.title}`}
                                            className="inline-flex h-6 w-6 items-center justify-center rounded-sm text-ink-muted transition-colors hover:bg-subtle hover:text-ink cursor-pointer"
                                        >
                                            <MoreHorizontal className="h-4 w-4" aria-hidden="true" />
                                        </button>
                                    </DropdownMenuTrigger>
                                    <DropdownMenuContent align="end" className="w-44">
                                        <DropdownMenuItem
                                            onSelect={() => router.visit(item.editUrl)}
                                            className="gap-2"
                                        >
                                            <Pencil className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />
                                            <span>Edit</span>
                                        </DropdownMenuItem>
                                        {collection.permissions.canPublish &&
                                            item.status !== 'published' && (
                                                <DropdownMenuItem
                                                    onSelect={() =>
                                                        executeBulkAction('publish', [item])
                                                    }
                                                    className="gap-2"
                                                >
                                                    <Send className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />
                                                    <span>Publish</span>
                                                </DropdownMenuItem>
                                            )}
                                        {collection.permissions.canEdit &&
                                            item.status !== 'draft' && (
                                                <DropdownMenuItem
                                                    onSelect={() =>
                                                        executeBulkAction('draft', [item])
                                                    }
                                                    className="gap-2"
                                                >
                                                    <FileText className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />
                                                    <span>Move to Draft</span>
                                                </DropdownMenuItem>
                                            )}
                                        {collection.permissions.canDelete && (
                                            <>
                                                <DropdownMenuSeparator />
                                                <DropdownMenuItem
                                                    destructive
                                                    onSelect={() => openDeleteConfirm([item])}
                                                    className="gap-2"
                                                >
                                                    <Trash2 className="h-3.5 w-3.5" aria-hidden="true" />
                                                    <span>Delete</span>
                                                </DropdownMenuItem>
                                            </>
                                        )}
                                    </DropdownMenuContent>
                                </DropdownMenu>
                            </div>
                        </div>
                    );
                },
            },
        ],
        [
            collection.permissions.canDelete,
            collection.permissions.canEdit,
            collection.permissions.canPublish,
            executeBulkAction,
            openDeleteConfirm,
        ],
    );

    const toggleableColumns = React.useMemo(
        () => [
            { id: 'status', label: 'Status' },
            { id: 'origin', label: 'Origin' },
            { id: 'author', label: 'Author' },
            { id: 'updated_at', label: 'Updated' },
        ],
        [],
    );

    const EmptyCollectionIcon = collection.handle === 'newsletters' ? Mail : FileText;
    const isEmptyCollection = totalInCollection === 0;
    const deleteNoun =
        deleteTargets.length === 1
            ? collection.singularTitle.toLowerCase()
            : collection.title.toLowerCase();

    const noResultsSentence = React.useMemo(() => {
        const lowerTitle = collection.title.toLowerCase();
        const parts: string[] = [];
        if (filters.q.trim()) {
            parts.push(`"${filters.q.trim()}"`);
        }
        if (filters.status !== 'all') {
            parts.push(`status ${statusDisplayLabel(filters.status)}`);
        }
        if (activeBlueprintOption) {
            parts.push(`blueprint ${activeBlueprintOption.title}`);
        }
        if (parts.length === 0) {
            return `No ${lowerTitle} match the current filters.`;
        }
        if (filters.q.trim() && filters.status !== 'all') {
            return `No ${lowerTitle} match "${filters.q.trim()}" with status ${statusDisplayLabel(filters.status)}.`;
        }
        return `No ${lowerTitle} match ${parts.join(' with ')}.`;
    }, [activeBlueprintOption, collection.title, filters.q, filters.status]);

    return (
        <StudioLayout
            activeSection="collections"
            activeCollectionHandle={collection.handle}
            breadcrumbs={[
                { label: 'Collections', href: `${cpPrefix}/collections` },
                { label: collection.title },
            ]}
            contentClassName="px-4 pb-24 pt-5 lg:px-8 lg:pb-24 lg:pt-7"
        >
            <Head title={collection.title} />

            <div className="mx-auto max-w-[1200px]">
                {/* Desktop Collection Header (`frame:h1pbrhercc`, `frame:nxjwh9dlsu`) */}
                <div className="hidden flex-wrap items-start justify-between gap-4 pb-5 lg:flex">
                    <div className="min-w-0">
                        <div className="text-[11px] font-medium uppercase tracking-[0.7px] text-ink-muted">
                            Collection
                        </div>
                        <div className="mt-1 flex items-baseline gap-2.5">
                            <h1 className="text-[26px] font-semibold leading-tight tracking-[-0.02em] text-ink">
                                {collection.title}
                            </h1>
                            <span className="text-sm text-ink-muted tabular-nums">
                                {totalInCollection}{' '}
                                {totalInCollection === 1 ? 'entry' : 'entries'}
                            </span>
                        </div>
                        <div className="mt-2 flex flex-wrap items-center gap-2 text-xs text-ink-muted">
                            {collection.route && (
                                <span className="inline-flex items-center gap-1.5 rounded-sm border border-border bg-subtle px-2 py-0.5 font-mono text-xs text-ink-secondary">
                                    <Link2 className="h-3 w-3 text-ink-muted" aria-hidden="true" />
                                    {collection.route}
                                </span>
                            )}
                            {collection.dated && (
                                <span>· Dated, ordered by publish date</span>
                            )}
                            {!collection.dated && collection.structured && (
                                <span>· Structured page hierarchy</span>
                            )}
                        </div>
                    </div>

                    <div className="flex items-center gap-2 pt-3">
                        {collection.structured && collection.treeUrl && (
                            <div
                                className="inline-flex h-8 items-center rounded-md border border-border bg-subtle p-0.5"
                                role="group"
                                aria-label="View mode"
                            >
                                <span className="inline-flex h-7 items-center gap-1.5 rounded-[5px] bg-surface px-2.5 text-xs font-medium text-ink shadow-xs">
                                    <Table2 className="h-3.5 w-3.5 text-ink" aria-hidden="true" />
                                    Table
                                </span>
                                <Link
                                    href={collection.treeUrl}
                                    className="inline-flex h-7 items-center gap-1.5 rounded-[5px] px-2.5 text-xs font-medium text-ink-secondary transition-colors hover:text-ink"
                                >
                                    <ListTree className="h-3.5 w-3.5" aria-hidden="true" />
                                    Tree
                                </Link>
                            </div>
                        )}
                        <Button asChild variant="outline" size="default" className="gap-1.5">
                            <Link href={`${cpPrefix}/blueprints`}>
                                <SlidersHorizontal className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />
                                <span>Configure</span>
                            </Link>
                        </Button>
                        {!isEmptyCollection && collection.permissions.canCreate && (
                            <Button asChild size="default" className="gap-1.5">
                                <Link href={collection.createUrl}>
                                    <Plus className="h-4 w-4" strokeWidth={2} aria-hidden="true" />
                                    <span>New {collection.singularTitle}</span>
                                </Link>
                            </Button>
                        )}
                    </div>
                </div>

                {/* Empty Collection State (`frame:nxjwh9dlsu`) */}
                {isEmptyCollection ? (
                    <div className="flex min-h-[460px] flex-col items-center justify-center rounded-lg border border-border bg-surface px-6 py-16 text-center">
                        <div className="grid h-11 w-11 place-items-center rounded-md border border-border bg-subtle text-ink-muted">
                            <EmptyCollectionIcon className="h-5 w-5" strokeWidth={1.75} aria-hidden="true" />
                        </div>
                        <h2 className="mt-4 text-base font-semibold text-ink">
                            No {collection.title.toLowerCase()} yet.
                        </h2>
                        <p className="mt-1.5 max-w-md text-sm leading-relaxed text-ink-secondary">
                            Entries you create here are saved as Markdown in{' '}
                            <code className="rounded-sm border border-border bg-subtle px-1.5 py-0.5 font-mono text-xs text-ink">
                                {collection.contentDir}
                            </code>
                            .
                        </p>
                        {collection.permissions.canCreate && (
                            <Button asChild className="mt-5 gap-1.5">
                                <Link href={collection.createUrl}>
                                    <Plus className="h-4 w-4" strokeWidth={2} aria-hidden="true" />
                                    <span>New {collection.singularTitle}</span>
                                </Link>
                            </Button>
                        )}
                        <div className="mt-4 inline-flex items-center gap-1.5 font-mono text-xs text-ink-muted">
                            <AiIcon className="h-3.5 w-3.5 text-ai" strokeWidth={1.75} aria-hidden="true" />
                            <span>
                                or ask an agent:{' '}
                                <span className="text-ink-secondary">
                                    upsert_entry collection={collection.handle}
                                </span>
                            </span>
                        </div>
                    </div>
                ) : (
                    <>
                        {/* Desktop Filter & Sort Toolbar (`frame:h1pbrhercc`, `frame:t4xyd8cb6u`) */}
                        <div className="mb-3 hidden flex-wrap items-center gap-2 lg:flex">
                            {/* Search Input */}
                            <div className="relative w-64">
                                <Search
                                    className="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-ink-muted"
                                    strokeWidth={1.75}
                                    aria-hidden="true"
                                />
                                <input
                                    type="search"
                                    value={searchText}
                                    onChange={(e) => setSearchText(e.target.value)}
                                    placeholder={`Search ${collection.title.toLowerCase()}`}
                                    aria-label={`Search ${collection.title.toLowerCase()}`}
                                    className="h-8 w-full rounded-md border border-border bg-surface pl-8 pr-7 text-[13px] text-ink placeholder:text-ink-muted transition-colors focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-border-focus"
                                />
                                {searchText && (
                                    <button
                                        type="button"
                                        onClick={() => {
                                            setSearchText('');
                                            applyFilters({ q: '', page: 1 });
                                        }}
                                        aria-label="Clear search"
                                        className="absolute right-2 top-1/2 -translate-y-1/2 text-ink-muted hover:text-ink cursor-pointer"
                                    >
                                        <X className="h-3.5 w-3.5" aria-hidden="true" />
                                    </button>
                                )}
                            </div>

                            {/* Status Filter */}
                            <DropdownMenu>
                                <DropdownMenuTrigger asChild>
                                    <button
                                        type="button"
                                        className={cn(
                                            'inline-flex h-8 items-center gap-1.5 rounded-md border px-2.5 text-[13px] transition-colors cursor-pointer',
                                            filters.status !== 'all'
                                                ? 'border-border-accent-soft bg-accent-soft text-ink'
                                                : 'border-border bg-surface text-ink-secondary hover:bg-subtle',
                                        )}
                                    >
                                        <span className="text-ink-muted">Status:</span>
                                        <span className="font-medium text-ink">
                                            {statusDisplayLabel(filters.status)}
                                        </span>
                                        <ChevronDown className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />
                                    </button>
                                </DropdownMenuTrigger>
                                <DropdownMenuContent align="start" className="w-40">
                                    <DropdownMenuRadioGroup
                                        value={filters.status}
                                        onValueChange={(value) =>
                                            applyFilters({ status: value, page: 1 })
                                        }
                                    >
                                        {STATUS_OPTIONS.map((opt) => (
                                            <DropdownMenuRadioItem key={opt.value} value={opt.value}>
                                                {opt.label}
                                            </DropdownMenuRadioItem>
                                        ))}
                                    </DropdownMenuRadioGroup>
                                </DropdownMenuContent>
                            </DropdownMenu>

                            {/* Blueprint Filter */}
                            {collection.blueprints.length > 0 && (
                                <DropdownMenu>
                                    <DropdownMenuTrigger asChild>
                                        <button
                                            type="button"
                                            className={cn(
                                                'inline-flex h-8 items-center gap-1.5 rounded-md border px-2.5 text-[13px] transition-colors cursor-pointer',
                                                filters.blueprint !== 'all'
                                                    ? 'border-border-accent-soft bg-accent-soft text-ink'
                                                    : 'border-border bg-surface text-ink-secondary hover:bg-subtle',
                                            )}
                                        >
                                            <span className="text-ink-muted">Blueprint:</span>
                                            <span className="font-medium text-ink">
                                                {activeBlueprintOption?.title ?? 'All'}
                                            </span>
                                            <ChevronDown className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />
                                        </button>
                                    </DropdownMenuTrigger>
                                    <DropdownMenuContent align="start" className="w-48">
                                        <DropdownMenuRadioGroup
                                            value={filters.blueprint}
                                            onValueChange={(value) =>
                                                applyFilters({ blueprint: value, page: 1 })
                                            }
                                        >
                                            <DropdownMenuRadioItem value="all">
                                                All
                                            </DropdownMenuRadioItem>
                                            {collection.blueprints.map((bp) => (
                                                <DropdownMenuRadioItem key={bp.key} value={bp.key}>
                                                    {bp.title}
                                                </DropdownMenuRadioItem>
                                            ))}
                                        </DropdownMenuRadioGroup>
                                    </DropdownMenuContent>
                                </DropdownMenu>
                            )}

                            {/* Site Filter Pill */}
                            {activeSiteOption && (
                                <DropdownMenu>
                                    <DropdownMenuTrigger asChild>
                                        <button
                                            type="button"
                                            className="inline-flex h-8 items-center gap-1.5 rounded-md border border-border-accent-soft bg-accent-soft px-2.5 text-[13px] transition-colors hover:bg-accent-soft/80 cursor-pointer"
                                        >
                                            <span className="text-ink-muted">Site:</span>
                                            <span className="font-medium text-ink">
                                                {activeSiteOption.code}
                                            </span>
                                            <ChevronDown className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />
                                        </button>
                                    </DropdownMenuTrigger>
                                    <DropdownMenuContent align="start" className="w-48">
                                        <DropdownMenuRadioGroup
                                            value={filters.site}
                                            onValueChange={(value) =>
                                                applyFilters({ site: value, page: 1 })
                                            }
                                        >
                                            {collection.sites.map((site) => (
                                                <DropdownMenuRadioItem
                                                    key={site.handle}
                                                    value={site.handle}
                                                >
                                                    <span className="mr-2 font-mono text-xs text-ink-secondary">
                                                        {site.code}
                                                    </span>
                                                    {site.name}
                                                </DropdownMenuRadioItem>
                                            ))}
                                        </DropdownMenuRadioGroup>
                                    </DropdownMenuContent>
                                </DropdownMenu>
                            )}

                            {hasActiveFilters && (
                                <button
                                    type="button"
                                    onClick={clearAllFilters}
                                    className="px-1.5 text-[13px] font-medium text-ink underline decoration-signal-strong underline-offset-2 transition-colors hover:decoration-signal cursor-pointer"
                                >
                                    Clear filters
                                </button>
                            )}

                            <div className="ml-auto flex items-center gap-2">
                                {/* Sort Dropdown */}
                                <DropdownMenu>
                                    <DropdownMenuTrigger asChild>
                                        <button
                                            type="button"
                                            className="inline-flex h-8 items-center gap-1.5 rounded-md border border-border bg-surface px-2.5 text-[13px] text-ink-secondary transition-colors hover:bg-subtle cursor-pointer"
                                        >
                                            <ArrowUpDown className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />
                                            <span className="text-ink-muted">Sort:</span>
                                            <span className="font-medium text-ink">
                                                {sortDisplayLabel(filters.sort, filters.dir)}
                                            </span>
                                            <ChevronDown className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />
                                        </button>
                                    </DropdownMenuTrigger>
                                    <DropdownMenuContent align="end" className="w-44">
                                        <DropdownMenuRadioGroup
                                            value={`${filters.sort}:${filters.dir}`}
                                            onValueChange={(val) => {
                                                const [col, dir] = val.split(':');
                                                applyFilters({
                                                    sort: col,
                                                    dir: dir === 'asc' ? 'asc' : 'desc',
                                                });
                                            }}
                                        >
                                            {SORT_OPTIONS.map((opt) => (
                                                <DropdownMenuRadioItem key={opt.value} value={opt.value}>
                                                    {opt.label}
                                                </DropdownMenuRadioItem>
                                            ))}
                                        </DropdownMenuRadioGroup>
                                    </DropdownMenuContent>
                                </DropdownMenu>

                                <DataTableColumnsMenu
                                    columns={toggleableColumns}
                                    visibility={columnVisibility}
                                    onVisibilityChange={setColumnVisibility}
                                />
                            </div>
                        </div>

                        {/* Mobile Horizontal Filter Chips & Sub-bar (`<1024px`, `frame:mnb9dpq99o`) */}
                        <div className="mb-3 space-y-2.5 lg:hidden">
                            <div className="flex items-center gap-2 overflow-x-auto pb-1">
                                {collection.structured && collection.treeUrl && (
                                    <Link
                                        href={collection.treeUrl}
                                        className="inline-flex h-8 shrink-0 items-center gap-1.5 rounded-md border border-border bg-surface px-2.5 text-[13px] font-medium text-ink"
                                    >
                                        <ListTree className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />
                                        <span>Tree view</span>
                                    </Link>
                                )}
                                <DropdownMenu>
                                    <DropdownMenuTrigger asChild>
                                        <button
                                            type="button"
                                            className={cn(
                                                'inline-flex h-8 shrink-0 items-center gap-1.5 rounded-md border px-2.5 text-[13px]',
                                                filters.status !== 'all'
                                                    ? 'border-border-accent-soft bg-accent-soft text-ink'
                                                    : 'border-border bg-surface text-ink-secondary',
                                            )}
                                        >
                                            <CircleDot className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />
                                            <span className="text-ink-muted">Status:</span>
                                            <span className="font-medium text-ink">
                                                {statusDisplayLabel(filters.status)}
                                            </span>
                                            <ChevronDown className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />
                                        </button>
                                    </DropdownMenuTrigger>
                                    <DropdownMenuContent align="start">
                                        <DropdownMenuRadioGroup
                                            value={filters.status}
                                            onValueChange={(v) => applyFilters({ status: v, page: 1 })}
                                        >
                                            {STATUS_OPTIONS.map((opt) => (
                                                <DropdownMenuRadioItem key={opt.value} value={opt.value}>
                                                    {opt.label}
                                                </DropdownMenuRadioItem>
                                            ))}
                                        </DropdownMenuRadioGroup>
                                    </DropdownMenuContent>
                                </DropdownMenu>

                                {collection.blueprints.length > 0 && (
                                    <DropdownMenu>
                                        <DropdownMenuTrigger asChild>
                                            <button
                                                type="button"
                                                className="inline-flex h-8 shrink-0 items-center gap-1.5 rounded-md border border-border bg-surface px-2.5 text-[13px] text-ink-secondary"
                                            >
                                                <LayoutTemplate className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />
                                                <span>{activeBlueprintOption?.title ?? 'Blueprint'}</span>
                                                <ChevronDown className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />
                                            </button>
                                        </DropdownMenuTrigger>
                                        <DropdownMenuContent align="start">
                                            <DropdownMenuRadioGroup
                                                value={filters.blueprint}
                                                onValueChange={(v) => applyFilters({ blueprint: v, page: 1 })}
                                            >
                                                <DropdownMenuRadioItem value="all">All</DropdownMenuRadioItem>
                                                {collection.blueprints.map((bp) => (
                                                    <DropdownMenuRadioItem key={bp.key} value={bp.key}>
                                                        {bp.title}
                                                    </DropdownMenuRadioItem>
                                                ))}
                                            </DropdownMenuRadioGroup>
                                        </DropdownMenuContent>
                                    </DropdownMenu>
                                )}

                                {activeSiteOption && (
                                    <DropdownMenu>
                                        <DropdownMenuTrigger asChild>
                                            <button
                                                type="button"
                                                className="inline-flex h-8 shrink-0 items-center gap-1.5 rounded-md border border-border bg-surface px-2.5 text-[13px] text-ink-secondary"
                                            >
                                                <Globe2 className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />
                                                <span className="text-ink-muted">Site:</span>
                                                <span className="font-medium text-ink">
                                                    {activeSiteOption.code}
                                                </span>
                                                <ChevronDown className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />
                                            </button>
                                        </DropdownMenuTrigger>
                                        <DropdownMenuContent align="start">
                                            <DropdownMenuRadioGroup
                                                value={filters.site}
                                                onValueChange={(v) => applyFilters({ site: v, page: 1 })}
                                            >
                                                {collection.sites.map((site) => (
                                                    <DropdownMenuRadioItem
                                                        key={site.handle}
                                                        value={site.handle}
                                                    >
                                                        {site.name}
                                                    </DropdownMenuRadioItem>
                                                ))}
                                            </DropdownMenuRadioGroup>
                                        </DropdownMenuContent>
                                    </DropdownMenu>
                                )}
                            </div>

                            <div className="flex items-center justify-between px-0.5 text-xs text-ink-muted tabular-nums">
                                <span>
                                    {entries.total} {entries.total === 1 ? 'entry' : 'entries'}
                                </span>
                                <DropdownMenu>
                                    <DropdownMenuTrigger asChild>
                                        <button
                                            type="button"
                                            className="inline-flex items-center gap-1 font-medium text-ink-secondary"
                                        >
                                            <ArrowUpDown className="h-3 w-3" aria-hidden="true" />
                                            <span>{sortDisplayLabel(filters.sort, filters.dir)}</span>
                                        </button>
                                    </DropdownMenuTrigger>
                                    <DropdownMenuContent align="end">
                                        <DropdownMenuRadioGroup
                                            value={`${filters.sort}:${filters.dir}`}
                                            onValueChange={(val) => {
                                                const [col, dir] = val.split(':');
                                                applyFilters({
                                                    sort: col,
                                                    dir: dir === 'asc' ? 'asc' : 'desc',
                                                });
                                            }}
                                        >
                                            {SORT_OPTIONS.map((opt) => (
                                                <DropdownMenuRadioItem key={opt.value} value={opt.value}>
                                                    {opt.label}
                                                </DropdownMenuRadioItem>
                                            ))}
                                        </DropdownMenuRadioGroup>
                                    </DropdownMenuContent>
                                </DropdownMenu>
                            </div>
                        </div>

                        {/* DataTable (Desktop 36px Grid + Mobile Stacked Rows + Sticky Bulk Bar) */}
                        <DataTable
                            data={entries.items}
                            columns={columns}
                            getRowId={(row) => row.id}
                            selectable
                            rowSelection={rowSelection}
                            onRowSelectionChange={setRowSelection}
                            columnVisibility={columnVisibility}
                            onColumnVisibilityChange={setColumnVisibility}
                            sortableColumnIds={['title', 'status', 'updated_at']}
                            sort={{
                                column: filters.sort,
                                dir: filters.dir,
                                onChange: (column, dir) => applyFilters({ sort: column, dir }),
                            }}
                            columnClassNames={{
                                updated_at: { head: 'text-right', cell: 'text-right' },
                            }}
                            onRowClick={(row) => router.visit(row.editUrl)}
                            pagination={{
                                total: entries.total,
                                page: entries.page,
                                perPage: entries.perPage,
                                totalPages: entries.totalPages,
                                hasPrev: entries.hasPrev,
                                hasNext: entries.hasNext,
                                onPageChange: (page) => applyFilters({ page }),
                            }}
                            emptyState={
                                <div className="flex flex-col items-center justify-center px-6 py-20 text-center">
                                    <div className="grid h-9 w-9 place-items-center rounded-md border border-border bg-subtle text-ink-muted">
                                        <Search className="h-4 w-4" strokeWidth={1.75} aria-hidden="true" />
                                    </div>
                                    <p className="mt-3 text-sm text-ink-secondary">
                                        {noResultsSentence}
                                    </p>
                                    <div className="mt-4 flex flex-wrap items-center justify-center gap-2">
                                        <Button
                                            type="button"
                                            variant="secondary"
                                            size="sm"
                                            onClick={clearAllFilters}
                                        >
                                            Clear filters
                                        </Button>
                                        <Button
                                            type="button"
                                            variant="outline"
                                            size="sm"
                                            onClick={openCommandPalette}
                                            className="gap-2"
                                        >
                                            <span>Search all collections</span>
                                            <Kbd>⌘K</Kbd>
                                        </Button>
                                    </div>
                                </div>
                            }
                            renderBulkActions={(selectedRows) => (
                                <div className="flex flex-wrap items-center gap-1.5">
                                    {collection.permissions.canPublish && (
                                        <Button
                                            type="button"
                                            size="sm"
                                            disabled={bulkPending || bulkAiBusy}
                                            onClick={() => executeBulkAction('publish', selectedRows)}
                                            className="h-7 gap-1.5 border-transparent bg-white px-2.5 text-xs text-[var(--p-ink-900)] hover:border-transparent hover:bg-[var(--p-bone-100)]"
                                        >
                                            <Send className="h-3.5 w-3.5" aria-hidden="true" />
                                            <span>Publish</span>
                                        </Button>
                                    )}
                                    {collection.permissions.canEdit && (
                                        <button
                                            type="button"
                                            disabled={bulkPending || bulkAiBusy}
                                            onClick={() => executeBulkAction('draft', selectedRows)}
                                            className="inline-flex h-7 items-center gap-1.5 rounded-sm px-2.5 text-xs font-medium text-floating-bar-ink transition-colors hover:bg-surface/10 disabled:opacity-50 cursor-pointer"
                                        >
                                            <FileText className="h-3.5 w-3.5 text-floating-bar-muted" aria-hidden="true" />
                                            <span>Move to Draft</span>
                                        </button>
                                    )}
                                    {collection.permissions.canEdit && (
                                        <DropdownMenu>
                                            <DropdownMenuTrigger asChild>
                                                <button
                                                    type="button"
                                                    disabled={bulkPending || bulkAiBusy}
                                                    data-testid="bulk-ai-menu-btn"
                                                    className="inline-flex h-7 items-center gap-1 rounded-sm px-2.5 text-xs font-medium text-floating-bar-ink transition-colors hover:bg-surface/10 disabled:opacity-50 cursor-pointer"
                                                >
                                                    {bulkAiBusy ? (
                                                        <Loader2
                                                            className="h-3.5 w-3.5 animate-spin text-ai"
                                                            aria-hidden="true"
                                                        />
                                                    ) : (
                                                        <AiIcon
                                                            className="h-3.5 w-3.5 text-ai"
                                                            strokeWidth={1.75}
                                                            aria-hidden="true"
                                                        />
                                                    )}
                                                    <span>AI</span>
                                                    <ChevronDown
                                                        className="h-3 w-3 text-floating-bar-muted"
                                                        aria-hidden="true"
                                                    />
                                                </button>
                                            </DropdownMenuTrigger>
                                            <DropdownMenuContent
                                                side="top"
                                                align="end"
                                                className="w-56"
                                            >
                                                {aiTextReady ? (
                                                    <>
                                                        <DropdownMenuItem
                                                            data-testid="bulk-ai-fill-seo-item"
                                                            disabled={bulkAiBusy}
                                                            onSelect={() =>
                                                                void executeBulkAiSeo(selectedRows)
                                                            }
                                                            className="gap-2"
                                                        >
                                                            <AiIcon
                                                                className="h-3.5 w-3.5 text-ai"
                                                                strokeWidth={1.75}
                                                                aria-hidden="true"
                                                            />
                                                            <span>Fill SEO metadata</span>
                                                        </DropdownMenuItem>
                                                        {isMultiSite && (
                                                            <DropdownMenuItem
                                                                data-testid="bulk-ai-translate-item"
                                                                disabled={bulkAiBusy}
                                                                onSelect={() =>
                                                                    void executeBulkAiTranslate(
                                                                        selectedRows,
                                                                    )
                                                                }
                                                                className="gap-2"
                                                            >
                                                                <Languages
                                                                    className="h-3.5 w-3.5 text-ai"
                                                                    strokeWidth={1.75}
                                                                    aria-hidden="true"
                                                                />
                                                                <span>Draft missing locales</span>
                                                            </DropdownMenuItem>
                                                        )}
                                                    </>
                                                ) : (
                                                    <>
                                                        <DropdownMenuItem
                                                            data-testid="bulk-ai-copy-seo-prompt-item"
                                                            onSelect={() =>
                                                                void handleCopyBulkSeoPrompt(
                                                                    selectedRows,
                                                                )
                                                            }
                                                            className="gap-2"
                                                        >
                                                            <Copy
                                                                className="h-3.5 w-3.5 text-ink-muted"
                                                                strokeWidth={1.75}
                                                                aria-hidden="true"
                                                            />
                                                            <span>Copy SEO MCP prompt</span>
                                                        </DropdownMenuItem>
                                                        {isMultiSite && (
                                                            <DropdownMenuItem
                                                                data-testid="bulk-ai-copy-translate-prompt-item"
                                                                onSelect={() =>
                                                                    void handleCopyBulkTranslatePrompt(
                                                                        selectedRows,
                                                                    )
                                                                }
                                                                className="gap-2"
                                                            >
                                                                <Copy
                                                                    className="h-3.5 w-3.5 text-ink-muted"
                                                                    strokeWidth={1.75}
                                                                    aria-hidden="true"
                                                                />
                                                                <span>
                                                                    Copy translation MCP prompt
                                                                </span>
                                                            </DropdownMenuItem>
                                                        )}
                                                    </>
                                                )}
                                            </DropdownMenuContent>
                                        </DropdownMenu>
                                    )}
                                    {collection.permissions.canDelete && (
                                        <>
                                            <span
                                                className="mx-0.5 h-4 w-px bg-floating-bar-border"
                                                aria-hidden="true"
                                            />
                                            <button
                                                type="button"
                                                disabled={bulkPending || bulkAiBusy}
                                                onClick={() => openDeleteConfirm(selectedRows)}
                                                className="inline-flex h-7 items-center gap-1.5 rounded-sm px-2 text-xs font-medium text-floating-bar-danger transition-colors hover:bg-danger/15 disabled:opacity-50 cursor-pointer"
                                            >
                                                <Trash2 className="h-3.5 w-3.5" aria-hidden="true" />
                                                <span>Delete</span>
                                            </button>
                                        </>
                                    )}
                                </div>
                            )}
                            renderMobileRow={(item) => (
                                <div className="px-4 py-3.5 transition-colors active:bg-subtle">
                                    <div className="flex items-start justify-between gap-3">
                                        <Link
                                            href={item.editUrl}
                                            className="min-w-0 flex-1"
                                        >
                                            <div className="text-[15px] font-medium leading-snug text-ink">
                                                {item.title}
                                            </div>
                                            <div className="mt-1 truncate font-mono text-xs text-ink-muted">
                                                {item.uri ?? `/${item.slug}`}
                                            </div>
                                        </Link>
                                        <DropdownMenu>
                                            <DropdownMenuTrigger asChild>
                                                <button
                                                    type="button"
                                                    aria-label={`Actions for ${item.title}`}
                                                    className="inline-flex h-7 w-7 shrink-0 items-center justify-center rounded-sm text-ink-muted hover:bg-subtle hover:text-ink"
                                                >
                                                    <MoreHorizontal className="h-4 w-4" aria-hidden="true" />
                                                </button>
                                            </DropdownMenuTrigger>
                                            <DropdownMenuContent align="end">
                                                <DropdownMenuItem
                                                    onSelect={() => router.visit(item.editUrl)}
                                                >
                                                    Edit
                                                </DropdownMenuItem>
                                                {collection.permissions.canPublish &&
                                                    item.status !== 'published' && (
                                                        <DropdownMenuItem
                                                            onSelect={() =>
                                                                executeBulkAction('publish', [item])
                                                            }
                                                        >
                                                            Publish
                                                        </DropdownMenuItem>
                                                    )}
                                                {collection.permissions.canDelete && (
                                                    <DropdownMenuItem
                                                        destructive
                                                        onSelect={() => openDeleteConfirm([item])}
                                                    >
                                                        Delete
                                                    </DropdownMenuItem>
                                                )}
                                            </DropdownMenuContent>
                                        </DropdownMenu>
                                    </div>
                                    <div className="mt-2.5 flex items-center gap-2.5 text-xs text-ink-secondary">
                                        {item.origin === 'mcp' ? (
                                            <McpBadge label={item.originLabel || 'MCP Draft'} />
                                        ) : (
                                            <StatusChip status={item.status} variant="pill" />
                                        )}
                                        <span className="flex min-w-0 items-center gap-1.5">
                                            <span
                                                className="grid h-5 w-5 shrink-0 place-items-center rounded-full border border-border bg-subtle text-[10px] font-semibold text-ink-secondary"
                                                aria-hidden="true"
                                            >
                                                {item.authorInitials}
                                            </span>
                                            <span className="truncate">{item.authorName}</span>
                                        </span>
                                        <span className="ml-auto shrink-0 font-mono text-xs text-ink-muted tabular-nums">
                                            {item.updatedRelative}
                                        </span>
                                    </div>
                                </div>
                            )}
                        />
                    </>
                )}
            </div>

            {/* Mobile Floating `+` Action Button (`frame:mnb9dpq99o`) */}
            {!isEmptyCollection && collection.permissions.canCreate && (
                <Link
                    href={collection.createUrl}
                    aria-label={`New ${collection.singularTitle}`}
                    className="fixed bottom-6 right-5 z-30 grid h-13 w-13 place-items-center rounded-full bg-accent text-on-accent shadow-md transition-colors hover:bg-accent-hover lg:hidden"
                >
                    <Plus className="h-6 w-6" strokeWidth={2} aria-hidden="true" />
                </Link>
            )}

            {/* Destructive Delete Confirm Dialog (`frame:vlfusm5nsn`: 480px, 12px radius, dimmed backdrop, NO blur) */}
            <AlertDialog
                open={deleteTargets.length > 0}
                onOpenChange={(open) => {
                    if (!open) {
                        setDeleteTargets([]);
                        setRemoveLinks(false);
                    }
                }}
            >
                <AlertDialogContent>
                    <AlertDialogHeader>
                        <div className="flex items-start gap-3.5">
                            <span
                                className="grid h-9 w-9 shrink-0 place-items-center rounded-md border border-danger-border bg-danger-soft text-danger"
                                aria-hidden="true"
                            >
                                <Trash2 className="h-4 w-4" strokeWidth={1.75} />
                            </span>
                            <div className="min-w-0 flex-1 space-y-1.5">
                                <AlertDialogTitle>
                                    Delete {deleteTargets.length} {deleteNoun}?
                                </AlertDialogTitle>
                                <AlertDialogDescription>
                                    These files will be removed from{' '}
                                    <code className="rounded-sm border border-border bg-subtle px-1.5 py-0.5 font-mono text-xs text-ink">
                                        {collection.contentDir}
                                    </code>
                                    .
                                    {aggregatedBacklinks.length > 0 && (
                                        <>
                                            {' '}
                                            {aggregatedBacklinks.length} other{' '}
                                            {aggregatedBacklinks.length === 1
                                                ? 'entry links'
                                                : 'entries link'}{' '}
                                            to {deleteTargets.length === 1 ? 'it' : 'them'}:
                                        </>
                                    )}
                                </AlertDialogDescription>
                            </div>
                        </div>
                    </AlertDialogHeader>

                    {aggregatedBacklinks.length > 0 && (
                        <div className="space-y-3 pl-12">
                            <div className="max-h-44 divide-y divide-border-row overflow-y-auto rounded-md border border-border bg-canvas">
                                {aggregatedBacklinks.map((link) => (
                                    <div
                                        key={`${link.entryId}:${link.field}`}
                                        className="flex items-center justify-between gap-3 px-3 py-2 text-[13px]"
                                    >
                                        <span className="flex min-w-0 items-center gap-2 font-medium text-ink">
                                            <FileText
                                                className="h-3.5 w-3.5 shrink-0 text-ink-muted"
                                                aria-hidden="true"
                                            />
                                            <span className="truncate">{link.title}</span>
                                        </span>
                                        <span className="shrink-0 font-mono text-xs text-ink-muted">
                                            {link.field}
                                        </span>
                                    </div>
                                ))}
                            </div>

                            <label className="flex items-center gap-2.5 text-[13px] text-ink-secondary cursor-pointer select-none">
                                <Checkbox
                                    checked={removeLinks}
                                    onCheckedChange={(checked) => setRemoveLinks(Boolean(checked))}
                                />
                                <span>Also remove these links</span>
                            </label>
                        </div>
                    )}

                    <AlertDialogFooter>
                        <AlertDialogCancel className="gap-2">
                            <span>Cancel</span>
                            <Kbd>Esc</Kbd>
                        </AlertDialogCancel>
                        <AlertDialogAction
                            variant="destructive"
                            disabled={bulkPending}
                            onClick={(e) => {
                                e.preventDefault();
                                executeBulkAction('delete', deleteTargets, {
                                    force: true,
                                    removeLinks,
                                });
                            }}
                            className="gap-1.5"
                        >
                            <Trash2 className="h-3.5 w-3.5" aria-hidden="true" />
                            <span>
                                Delete {deleteTargets.length} {deleteNoun}
                            </span>
                        </AlertDialogAction>
                    </AlertDialogFooter>
                </AlertDialogContent>
            </AlertDialog>
        </StudioLayout>
    );
}
