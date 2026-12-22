import * as React from 'react';
import { Head, Link, router, usePage } from '@inertiajs/react';
import type { RowSelectionState } from '@tanstack/react-table';
import {
    ArrowUpDown,
    ChevronDown,
    Copy,
    Link2,
    List,
    MoreHorizontal,
    Pencil,
    Plus,
    Search,
    SlidersHorizontal,
    Tag,
    TagIcon,
    Trash2,
    X,
} from 'lucide-react';
import { toast } from 'sonner';
import { DataTable, type StudioColumnDef } from '@/components/studio/DataTable';
import { SlideoutStackHost } from '@/components/studio/SlideoutDrawer';
import { SlideoutStackProvider, useSlideoutStack } from '@/components/studio/SlideoutStackContext';
import { DeleteTermsDialog, type TermDeleteTarget } from '@/components/taxonomies/DeleteTermsDialog';
import { defaultTaxonomyRoute } from '@/components/taxonomies/shared';
import { TaxonomySettingsBody } from '@/components/taxonomies/TaxonomySettingsBody';
import { TermSlideoutBody } from '@/components/taxonomies/TermSlideoutBody';
import { Button } from '@/components/ui/button';
import {
    Dialog,
    DialogContent,
    DialogDescription,
    DialogFooter,
    DialogHeader,
    DialogTitle,
} from '@/components/ui/dialog';
import {
    DropdownMenu,
    DropdownMenuContent,
    DropdownMenuItem,
    DropdownMenuRadioGroup,
    DropdownMenuRadioItem,
    DropdownMenuSeparator,
    DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import { Input } from '@/components/ui/input';
import { Kbd } from '@/components/ui/kbd';
import { Label } from '@/components/ui/label';
import { useReturnFocus } from '@/hooks/useReturnFocus';
import { StudioLayout } from '@/layouts/StudioLayout';
import { collectionIcon } from '@/lib/collectionIcon';
import {
    buildJsonHeaders,
    cpFetch,
    resolveCpPrefixFromDom,
    sanitizeRelativeCpPrefix,
} from '@/lib/csrf';
import { cn } from '@/lib/utils';
import type {
    PaginatedTerms,
    TaxonomyCollectionOption,
    TaxonomyFilters,
    TaxonomyMeta,
    TaxonomyTermRow,
} from '@/types/blueprint';
import type { SharedPageProps } from '@/types/inertia';

export interface TaxonomiesIndexProps {
    taxonomy: TaxonomyMeta;
    terms: PaginatedTerms;
    filters: TaxonomyFilters;
    totalInTaxonomy: number;
    collectionOptions: TaxonomyCollectionOption[];
}

/** Props refreshed after a term or setting changes (`nav` carries the rail counts). */
const REFRESH_PROPS = ['taxonomy', 'terms', 'filters', 'totalInTaxonomy', 'nav'];

const NO_TARGETS: TermDeleteTarget[] = [];

const USAGE_OPTIONS = [
    { value: 'all', label: 'All' },
    { value: 'used', label: 'Used' },
    { value: 'unused', label: 'Unused' },
] as const;

const SORT_OPTIONS = [
    { value: 'entries:desc', column: 'entries', dir: 'desc' as const, label: 'Most entries' },
    { value: 'title:asc', column: 'title', dir: 'asc' as const, label: 'Name A–Z' },
    { value: 'updated_at:desc', column: 'updated_at', dir: 'desc' as const, label: 'Last updated' },
] as const;

function slugifyInput(raw: string): string {
    return raw
        .trim()
        .toLowerCase()
        .replace(/[^a-z0-9]+/g, '-')
        .replace(/^-+|-+$/g, '');
}

/**
 * Taxonomy Terms Index page (`T4.5`), translating Paraframe `frame:783sqr249r` (`Tags: taxonomy terms`):
 * - Breadcrumb `Taxonomies > Tags`, header count, route pill, `Used by ...`, `Configure`, `+ New Tag`
 * - Filter toolbar (`Search tags`, `Used in`, `Usage`, `Sort: Most entries`)
 * - Compact 36px table with Term + mono slug, tabular Entries count, collection chips / dashed Unused pill, Updated
 * - Row menu and bulk delete (`frame:hrkyy801wc`), term slideout (`frame:2goa7uwck5`), delete confirm
 *   (`frame:o0vp1lrtod`) and settings slideout (`frame:wzkjnvanfy`)
 *
 * `?new=1` opens the create dialog and `?configure=1` the settings, for links from the Taxonomies index.
 */
export default function TaxonomiesIndex(props: TaxonomiesIndexProps) {
    return (
        <SlideoutStackProvider>
            <TaxonomyTermsWorkspace {...props} />
            <SlideoutStackHost rootLabel={props.taxonomy.title} />
        </SlideoutStackProvider>
    );
}

function TaxonomyTermsWorkspace({
    taxonomy,
    terms,
    filters,
    totalInTaxonomy,
    collectionOptions,
}: TaxonomiesIndexProps) {
    const page = usePage<SharedPageProps>();
    const cpPrefix = page.props.brand?.cpPrefix
        ? sanitizeRelativeCpPrefix(page.props.brand.cpPrefix)
        : resolveCpPrefixFromDom();
    const [searchText, setSearchText] = React.useState(filters.q);
    const [rowSelection, setRowSelection] = React.useState<RowSelectionState>({});
    const [createOpen, setCreateOpen] = React.useState(false);
    const [newTitle, setNewTitle] = React.useState('');
    const [newSlug, setNewSlug] = React.useState('');
    const [slugEdited, setSlugEdited] = React.useState(false);
    const [createError, setCreateError] = React.useState<string | null>(null);
    const [creating, setCreating] = React.useState(false);
    const [deleteTargets, setDeleteTargets] = React.useState<TermDeleteTarget[]>(NO_TARGETS);
    const { setOpener: setCreateOpener, onCloseAutoFocus: onCreateCloseAutoFocus } =
        useReturnFocus();
    const { setOpener: setDeleteOpener, onCloseAutoFocus: onDeleteCloseAutoFocus } =
        useReturnFocus();
    const newButtonRef = React.useRef<HTMLButtonElement | null>(null);
    const configureButtonRef = React.useRef<HTMLButtonElement | null>(null);
    /** Set when leaving on purpose, so the unsaved-changes guard stays quiet. */
    const bypassLeaveGuardRef = React.useRef(false);
    const deleteFromLayerRef = React.useRef<string | null>(null);
    const {
        layers,
        openCustomSlideout,
        requestClose,
        forcePopLayer,
        hasDirtySlideouts,
    } = useSlideoutStack();

    const refresh = React.useCallback(() => {
        router.reload({ only: REFRESH_PROPS });
    }, []);

    const openCreate = (event: React.MouseEvent<HTMLElement>) => {
        setCreateOpener(event.currentTarget);
        setCreateOpen(true);
    };

    const requestDelete = React.useCallback(
        (targets: TermDeleteTarget[], opener: HTMLElement | null, layerId?: string) => {
            setDeleteOpener(opener);
            deleteFromLayerRef.current = layerId ?? null;
            setDeleteTargets(targets);
        },
        [setDeleteOpener],
    );

    const openTerm = React.useCallback(
        (term: TaxonomyTermRow, opener: HTMLElement | null) => {
            openCustomSlideout({
                openerElement: opener,
                title: `Edit ${taxonomy.singularTitle} · ${term.title}`,
                subtitle: term.sourcePath.replace(/^content\//, ''),
                parentTitle: taxonomy.title,
                renderContent: ({ layerId, depth }) => (
                    <TermSlideoutBody
                        layerId={layerId}
                        depth={depth}
                        jsonUrl={term.editUrl}
                        taxonomyTitle={taxonomy.title}
                        onSaved={refresh}
                        onRequestDelete={(target, id, button) =>
                            requestDelete([target], button, id)
                        }
                    />
                ),
            });
        },
        [openCustomSlideout, refresh, requestDelete, taxonomy.singularTitle, taxonomy.title],
    );

    const reopenSettingsRef = React.useRef(false);
    const openSettings = React.useCallback(() => {
        openCustomSlideout({
            title: `Configure taxonomy · ${taxonomy.title}`,
            subtitle: `taxonomies/${taxonomy.handle}`,
            hideTrail: true,
            openerElement: configureButtonRef.current,
            renderContent: ({ layerId, depth }) => (
                <TaxonomySettingsBody
                    layerId={layerId}
                    depth={depth}
                    taxonomy={taxonomy}
                    collectionOptions={collectionOptions}
                    cpPrefix={cpPrefix}
                    onSaved={refresh}
                    onReload={() => {
                        reopenSettingsRef.current = true;
                        refresh();
                    }}
                    onDeleted={() => {
                        bypassLeaveGuardRef.current = true;
                        router.visit(`${cpPrefix}/taxonomies`, {
                            onFinish: () => {
                                bypassLeaveGuardRef.current = false;
                            },
                        });
                    }}
                />
            ),
        });
    }, [collectionOptions, cpPrefix, openCustomSlideout, refresh, taxonomy]);

    // After a settings conflict, reopen the slideout on the version that was just loaded.
    React.useEffect(() => {
        if (!reopenSettingsRef.current) return;
        reopenSettingsRef.current = false;
        openSettings();
    }, [openSettings]);

    // Deep links from the Taxonomies index. The parameter is dropped so a reload stays closed.
    const handledDeepLinkRef = React.useRef(false);
    React.useEffect(() => {
        if (handledDeepLinkRef.current) return;
        handledDeepLinkRef.current = true;
        const params = new URLSearchParams(window.location.search);
        const wantsNew = params.get('new') === '1';
        const wantsSettings = params.get('configure') === '1';
        if (!wantsNew && !wantsSettings) return;
        if (wantsNew && taxonomy.canManage) {
            setCreateOpener(newButtonRef.current);
            setCreateOpen(true);
        } else if (wantsSettings && taxonomy.canConfigure) {
            openSettings();
        }
        params.delete('new');
        params.delete('configure');
        const rest = params.toString();
        router.replace({
            url: `${window.location.pathname}${rest ? `?${rest}` : ''}`,
            preserveState: true,
            preserveScroll: true,
        });
    }, [openSettings, setCreateOpener, taxonomy.canConfigure, taxonomy.canManage]);

    // Leaving with unsaved slideout changes asks first (`R4.1 §5.4`).
    const dirtyLayerId = [...layers].reverse().find((layer) => layer.isDirty)?.id;
    React.useEffect(() => {
        if (!hasDirtySlideouts) return;
        const onBeforeUnload = (event: BeforeUnloadEvent) => {
            if (bypassLeaveGuardRef.current) return;
            event.preventDefault();
            event.returnValue = '';
        };
        window.addEventListener('beforeunload', onBeforeUnload);
        const removeListener = router.on('before', (event) => {
            const { visit } = event.detail;
            // Prefetches and this page's own partial reloads don't leave the page.
            if (bypassLeaveGuardRef.current || visit.prefetch || visit.only.length > 0) return;
            event.preventDefault();
            requestClose(dirtyLayerId);
        });
        return () => {
            window.removeEventListener('beforeunload', onBeforeUnload);
            removeListener();
        };
    }, [dirtyLayerId, hasDirtySlideouts, requestClose]);

    React.useEffect(() => {
        setSearchText(filters.q);
    }, [filters.q]);

    const applyFilters = React.useCallback(
        (patch: Partial<TaxonomyFilters>) => {
            const next: TaxonomyFilters = {
                ...filters,
                ...patch,
                page: patch.page ?? 1,
            };
            const params: Record<string, string | number> = {};
            if (next.q.trim()) params.q = next.q.trim();
            if (next.collection && next.collection !== 'all') params.collection = next.collection;
            if (next.usage && next.usage !== 'all') params.usage = next.usage;
            if (next.site) params.site = next.site;
            if (next.sort) params.sort = next.sort;
            if (next.dir) params.dir = next.dir;
            if (next.page > 1) params.page = next.page;

            router.get(taxonomy.indexUrl, params, {
                only: ['terms', 'filters'],
                preserveState: true,
                preserveScroll: true,
                replace: true,
            });
        },
        [filters, taxonomy.indexUrl],
    );

    const mountedRef = React.useRef(false);
    React.useEffect(() => {
        if (!mountedRef.current) {
            mountedRef.current = true;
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
        (Boolean(filters.collection) && filters.collection !== 'all') ||
        (Boolean(filters.usage) && filters.usage !== 'all');

    const clearFilters = () => {
        setSearchText('');
        applyFilters({ q: '', collection: 'all', usage: 'all', page: 1 });
    };

    const handleCreateTerm = async (event: React.FormEvent) => {
        event.preventDefault();
        if (!newTitle.trim() || creating) return;
        setCreating(true);
        setCreateError(null);
        try {
            const resp = await cpFetch(taxonomy.createTermUrl, {
                method: 'POST',
                credentials: 'same-origin',
                headers: buildJsonHeaders(),
                body: JSON.stringify({
                    title: newTitle.trim(),
                    slug: newSlug.trim() || undefined,
                    site: filters.site,
                }),
            });
            const body = (await resp.json().catch(() => ({}))) as {
                message?: string;
                errors?: Record<string, string[]>;
            };
            if (!resp.ok) {
                const firstErr =
                    body.errors && Object.values(body.errors)[0]?.[0];
                setCreateError(firstErr || body.message || 'Could not create term.');
                return;
            }
            toast.success(`Created "${newTitle.trim()}".`);
            setCreateOpen(false);
            setNewTitle('');
            setNewSlug('');
            setSlugEdited(false);
            refresh();
        } catch {
            setCreateError('Network error while creating term.');
        } finally {
            setCreating(false);
        }
    };

    const activeCollectionOption = taxonomy.collections.find(
        (c) => c.handle === filters.collection,
    );
    const activeUsageLabel =
        USAGE_OPTIONS.find((u) => u.value === filters.usage)?.label ?? 'All';
    const activeSortLabel =
        SORT_OPTIONS.find((s) => s.column === filters.sort && s.dir === filters.dir)?.label ??
        'Most entries';

    const columns = React.useMemo<StudioColumnDef<TaxonomyTermRow, unknown>[]>(
        () => [
            {
                id: 'title',
                accessorKey: 'title',
                header: 'Term',
                enableHiding: false,
                cell: ({ row }) => {
                    const term = row.original;
                    return (
                        <div className="py-1 leading-tight">
                            <button
                                type="button"
                                aria-label={`${taxonomy.canManage ? 'Edit' : 'View'} ${term.title}`}
                                onClick={(event) => openTerm(term, event.currentTarget)}
                                className="cursor-pointer rounded-sm text-left font-medium text-ink decoration-signal-strong underline-offset-[3px] hover:underline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-border-focus"
                            >
                                {term.title}
                            </button>
                            <div className="mt-0.5 font-mono text-[11px] text-ink-muted">
                                {term.slug}
                            </div>
                        </div>
                    );
                },
            },
            {
                id: 'entries',
                accessorKey: 'entryCount',
                header: 'Entries',
                cell: ({ row }) => {
                    const count = row.original.entryCount;
                    return (
                        <span
                            className={cn(
                                'font-medium tabular-nums',
                                count === 0 ? 'text-ink-muted' : 'text-ink',
                            )}
                        >
                            {count}
                        </span>
                    );
                },
            },
            {
                id: 'used_in',
                header: 'Used in',
                cell: ({ row }) => {
                    const term = row.original;
                    if (term.unused || term.usedIn.length === 0) {
                        return (
                            <span className="inline-flex items-center gap-1 rounded-sm border border-dashed border-border-strong bg-canvas px-2 py-0.5 text-xs text-ink-muted">
                                <Tag className="h-3 w-3 opacity-60" aria-hidden="true" />
                                <span>Unused</span>
                            </span>
                        );
                    }
                    return (
                        <div className="flex flex-wrap items-center gap-1.5">
                            {term.usedIn.map((col) => {
                                const Icon = collectionIcon(col.handle);
                                return (
                                    <Link
                                        key={col.handle}
                                        href={`${cpPrefix}/collections/${col.handle}`}
                                        onClick={(e) => e.stopPropagation()}
                                        className="inline-flex items-center gap-1 rounded-sm border border-border bg-subtle px-2 py-0.5 text-xs font-medium text-ink-secondary transition-colors hover:border-border-strong hover:text-ink"
                                    >
                                        <Icon className="h-3 w-3 text-ink-muted" aria-hidden="true" />
                                        <span>{col.title}</span>
                                    </Link>
                                );
                            })}
                        </div>
                    );
                },
            },
            {
                id: 'updated_at',
                accessorKey: 'updatedLabel',
                header: 'Updated',
                cell: ({ row }) => {
                    const term = row.original;
                    return (
                        <div className="flex items-center justify-end gap-2">
                            <span className="font-mono text-xs text-ink-muted tabular-nums whitespace-nowrap">
                                {term.updatedLabel}
                            </span>
                            <TermRowMenu
                                term={term}
                                cpPrefix={cpPrefix}
                                canManage={taxonomy.canManage}
                                onEdit={(trigger) => openTerm(term, trigger)}
                                onDelete={(trigger) => requestDelete([term], trigger)}
                            />
                        </div>
                    );
                },
            },
        ],
        [cpPrefix, openTerm, requestDelete, taxonomy.canManage],
    );

    return (
        <StudioLayout
            activeSection="taxonomies"
            activeTaxonomyHandle={taxonomy.handle}
            breadcrumbs={[
                { label: 'Taxonomies', href: `${cpPrefix}/taxonomies` },
                { label: taxonomy.title },
            ]}
            contentClassName="px-4 pb-24 pt-5 lg:px-8 lg:pb-24 lg:pt-7"
        >
            <Head title={taxonomy.title} />

            <div className="mx-auto max-w-[1200px]">
                {/* Header (`frame:783sqr249r`) */}
                <div className="flex flex-wrap items-start justify-between gap-4 pb-5">
                    <div className="min-w-0">
                        <div className="text-[11px] font-medium uppercase tracking-[0.7px] text-ink-muted">
                            Taxonomy
                        </div>
                        <div className="mt-1 flex items-baseline gap-2.5">
                            <h1 className="text-[26px] font-semibold leading-tight tracking-[-0.02em] text-ink">
                                {taxonomy.title}
                            </h1>
                            <span className="text-sm text-ink-muted tabular-nums">
                                {totalInTaxonomy} {totalInTaxonomy === 1 ? 'term' : 'terms'}
                            </span>
                        </div>
                        <div className="mt-2 flex flex-wrap items-center gap-2 text-xs text-ink-muted">
                            <span
                                title={taxonomy.route ? undefined : 'Default route'}
                                className={cn(
                                    'inline-flex items-center gap-1.5 rounded-sm border px-2 py-0.5 font-mono text-xs',
                                    taxonomy.route
                                        ? 'border-border bg-subtle text-ink-secondary'
                                        : 'border-transparent text-ink-muted',
                                )}
                            >
                                <Link2 className="h-3 w-3 text-ink-muted" aria-hidden="true" />
                                {taxonomy.route ?? defaultTaxonomyRoute(taxonomy.handle)}
                            </span>
                            <span>· {taxonomy.usedBySummary}</span>
                        </div>
                    </div>

                    <div className="flex items-center gap-2 pt-2">
                        {taxonomy.canConfigure && (
                            <Button
                                type="button"
                                variant="outline"
                                size="default"
                                ref={configureButtonRef}
                                onClick={openSettings}
                                className="gap-1.5"
                            >
                                <SlidersHorizontal className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />
                                <span>Configure</span>
                            </Button>
                        )}
                        {taxonomy.canManage && (
                            <Button
                                type="button"
                                size="default"
                                ref={newButtonRef}
                                onClick={openCreate}
                                className="gap-1.5"
                            >
                                <Plus className="h-4 w-4" strokeWidth={2} aria-hidden="true" />
                                <span>New {taxonomy.singularTitle}</span>
                            </Button>
                        )}
                    </div>
                </div>

                {totalInTaxonomy === 0 ? (
                    <div className="flex min-h-[420px] flex-col items-center justify-center rounded-lg border border-border bg-surface px-6 py-16 text-center">
                        <div className="grid h-11 w-11 place-items-center rounded-md border border-border bg-subtle text-ink-muted">
                            <TagIcon className="h-5 w-5" strokeWidth={1.75} aria-hidden="true" />
                        </div>
                        <h2 className="mt-4 text-base font-semibold text-ink">
                            No {taxonomy.title.toLowerCase()} yet.
                        </h2>
                        <p className="mt-1.5 max-w-md text-sm text-ink-secondary">
                            Terms you create here are saved as YAML in{' '}
                            <code className="rounded-sm border border-border bg-subtle px-1.5 py-0.5 font-mono text-xs text-ink">
                                content/taxonomies/{taxonomy.handle}/
                            </code>
                            .
                        </p>
                        {taxonomy.canManage && (
                            <Button
                                type="button"
                                onClick={openCreate}
                                className="mt-5 gap-1.5"
                            >
                                <Plus className="h-4 w-4" strokeWidth={2} aria-hidden="true" />
                                <span>New {taxonomy.singularTitle}</span>
                            </Button>
                        )}
                    </div>
                ) : (
                    <>
                        {/* Toolbar */}
                        <div className="mb-3 flex flex-wrap items-center gap-2">
                            <div className="relative w-full sm:w-64">
                                <Search
                                    className="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-ink-muted"
                                    strokeWidth={1.75}
                                    aria-hidden="true"
                                />
                                <input
                                    type="search"
                                    value={searchText}
                                    onChange={(e) => setSearchText(e.target.value)}
                                    placeholder={`Search ${taxonomy.title.toLowerCase()}`}
                                    aria-label={`Search ${taxonomy.title.toLowerCase()}`}
                                    className="h-8 w-full rounded-md border border-border bg-surface pl-8 pr-7 text-[13px] text-ink placeholder:text-ink-muted focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-border-focus"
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

                            {taxonomy.collections.length > 0 && (
                                <DropdownMenu>
                                    <DropdownMenuTrigger asChild>
                                        <button
                                            type="button"
                                            className={cn(
                                                'inline-flex h-8 items-center gap-1.5 rounded-md border px-2.5 text-[13px] transition-colors cursor-pointer',
                                                filters.collection !== 'all'
                                                    ? 'border-border-accent-soft bg-accent-soft text-ink'
                                                    : 'border-border bg-surface text-ink-secondary hover:bg-subtle',
                                            )}
                                        >
                                            <span className="text-ink-muted">Used in:</span>
                                            <span className="font-medium text-ink">
                                                {activeCollectionOption?.title ?? 'All collections'}
                                            </span>
                                            <ChevronDown className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />
                                        </button>
                                    </DropdownMenuTrigger>
                                    <DropdownMenuContent align="start" className="w-48">
                                        <DropdownMenuRadioGroup
                                            value={filters.collection}
                                            onValueChange={(v) =>
                                                applyFilters({ collection: v, page: 1 })
                                            }
                                        >
                                            <DropdownMenuRadioItem value="all">
                                                All collections
                                            </DropdownMenuRadioItem>
                                            {taxonomy.collections.map((col) => (
                                                <DropdownMenuRadioItem
                                                    key={col.handle}
                                                    value={col.handle}
                                                >
                                                    {col.title}
                                                </DropdownMenuRadioItem>
                                            ))}
                                        </DropdownMenuRadioGroup>
                                    </DropdownMenuContent>
                                </DropdownMenu>
                            )}

                            <DropdownMenu>
                                <DropdownMenuTrigger asChild>
                                    <button
                                        type="button"
                                        className={cn(
                                            'inline-flex h-8 items-center gap-1.5 rounded-md border px-2.5 text-[13px] transition-colors cursor-pointer',
                                            filters.usage !== 'all'
                                                ? 'border-border-accent-soft bg-accent-soft text-ink'
                                                : 'border-border bg-surface text-ink-secondary hover:bg-subtle',
                                        )}
                                    >
                                        <span className="text-ink-muted">Usage:</span>
                                        <span className="font-medium text-ink">
                                            {activeUsageLabel}
                                        </span>
                                        <ChevronDown className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />
                                    </button>
                                </DropdownMenuTrigger>
                                <DropdownMenuContent align="start" className="w-36">
                                    <DropdownMenuRadioGroup
                                        value={filters.usage}
                                        onValueChange={(v) => applyFilters({ usage: v, page: 1 })}
                                    >
                                        {USAGE_OPTIONS.map((opt) => (
                                            <DropdownMenuRadioItem key={opt.value} value={opt.value}>
                                                {opt.label}
                                            </DropdownMenuRadioItem>
                                        ))}
                                    </DropdownMenuRadioGroup>
                                </DropdownMenuContent>
                            </DropdownMenu>

                            {hasActiveFilters && (
                                <button
                                    type="button"
                                    onClick={clearFilters}
                                    className="px-1.5 text-[13px] font-medium text-ink underline decoration-signal-strong underline-offset-2 hover:decoration-signal cursor-pointer"
                                >
                                    Clear filters
                                </button>
                            )}

                            <div className="ml-auto">
                                <DropdownMenu>
                                    <DropdownMenuTrigger asChild>
                                        <button
                                            type="button"
                                            className="inline-flex h-8 items-center gap-1.5 rounded-md border border-border bg-surface px-2.5 text-[13px] text-ink-secondary transition-colors hover:bg-subtle cursor-pointer"
                                        >
                                            <ArrowUpDown className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />
                                            <span className="text-ink-muted">Sort:</span>
                                            <span className="font-medium text-ink">
                                                {activeSortLabel}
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
                            </div>
                        </div>

                        <DataTable
                            data={terms.items}
                            columns={columns}
                            getRowId={(row) => row.id}
                            selectable={taxonomy.canManage}
                            rowSelection={rowSelection}
                            onRowSelectionChange={setRowSelection}
                            sortableColumnIds={['title', 'entries', 'updated_at']}
                            sort={{
                                column: filters.sort,
                                dir: filters.dir,
                                onChange: (column, dir) => applyFilters({ sort: column, dir }),
                            }}
                            columnClassNames={{
                                entries: { head: 'text-right w-28', cell: 'text-right w-28' },
                                updated_at: { head: 'text-right', cell: 'text-right' },
                            }}
                            pagination={{
                                total: terms.total,
                                page: terms.page,
                                perPage: terms.perPage,
                                totalPages: terms.totalPages,
                                hasPrev: terms.hasPrev,
                                hasNext: terms.hasNext,
                                onPageChange: (page) => applyFilters({ page }),
                            }}
                            emptyState={
                                <div className="flex flex-col items-center justify-center px-6 py-16 text-center">
                                    <div className="grid h-9 w-9 place-items-center rounded-md border border-border bg-subtle text-ink-muted">
                                        <Search className="h-4 w-4" aria-hidden="true" />
                                    </div>
                                    <p className="mt-3 text-sm text-ink-secondary">
                                        No {taxonomy.title.toLowerCase()} match the active filters.
                                    </p>
                                    <Button
                                        type="button"
                                        variant="secondary"
                                        size="sm"
                                        onClick={clearFilters}
                                        className="mt-4"
                                    >
                                        Clear filters
                                    </Button>
                                </div>
                            }
                            renderBulkActions={(selectedTerms) => (
                                <button
                                    type="button"
                                    onClick={(event) =>
                                        requestDelete(selectedTerms, event.currentTarget)
                                    }
                                    className="inline-flex h-7 items-center gap-1.5 rounded-sm px-2 text-xs font-medium text-floating-bar-danger transition-colors hover:bg-danger/15 cursor-pointer"
                                >
                                    <Trash2 className="h-3.5 w-3.5" aria-hidden="true" />
                                    <span>Delete</span>
                                </button>
                            )}
                            renderMobileRow={(term) => (
                                <div className="px-4 py-3.5">
                                    <div className="flex items-start justify-between gap-2">
                                        <div>
                                            <button
                                                type="button"
                                                aria-label={`${taxonomy.canManage ? 'Edit' : 'View'} ${term.title}`}
                                                onClick={(event) => openTerm(term, event.currentTarget)}
                                                className="cursor-pointer text-left text-[15px] font-medium text-ink"
                                            >
                                                {term.title}
                                            </button>
                                            <div className="mt-0.5 font-mono text-xs text-ink-muted">
                                                {term.slug}
                                            </div>
                                        </div>
                                        <div className="flex shrink-0 items-center gap-1.5">
                                            <span className="text-xs font-medium text-ink-secondary tabular-nums">
                                                {term.entryCount}{' '}
                                                {term.entryCount === 1 ? 'entry' : 'entries'}
                                            </span>
                                            <TermRowMenu
                                                term={term}
                                                cpPrefix={cpPrefix}
                                                canManage={taxonomy.canManage}
                                                onEdit={(trigger) => openTerm(term, trigger)}
                                                onDelete={(trigger) => requestDelete([term], trigger)}
                                            />
                                        </div>
                                    </div>
                                    <div className="mt-2 flex items-center justify-between gap-2">
                                        <div className="flex flex-wrap gap-1.5">
                                            {term.unused ? (
                                                <span className="inline-flex items-center rounded-sm border border-dashed border-border-strong px-2 py-0.5 text-xs text-ink-muted">
                                                    Unused
                                                </span>
                                            ) : (
                                                term.usedIn.map((col) => (
                                                    <span
                                                        key={col.handle}
                                                        className="inline-flex items-center gap-1 rounded-sm border border-border bg-subtle px-2 py-0.5 text-xs text-ink-secondary"
                                                    >
                                                        {col.title}
                                                    </span>
                                                ))
                                            )}
                                        </div>
                                        <span className="font-mono text-xs text-ink-muted tabular-nums">
                                            {term.updatedRelative}
                                        </span>
                                    </div>
                                </div>
                            )}
                        />
                    </>
                )}
            </div>

            {/* Create Term Dialog */}
            <Dialog open={createOpen} onOpenChange={setCreateOpen}>
                <DialogContent
                    className="max-w-[480px]"
                    onCloseAutoFocus={onCreateCloseAutoFocus}
                >
                    <DialogHeader>
                        <DialogTitle>New {taxonomy.singularTitle}</DialogTitle>
                        <DialogDescription>
                            Saved as YAML in{' '}
                            <code className="font-mono text-xs text-ink">
                                content/taxonomies/{taxonomy.handle}/
                            </code>
                            .
                        </DialogDescription>
                    </DialogHeader>
                    <form onSubmit={handleCreateTerm} className="space-y-4">
                        <div className="space-y-1.5">
                            <Label htmlFor="new-term-title">Title</Label>
                            <Input
                                id="new-term-title"
                                value={newTitle}
                                onChange={(e) => {
                                    const next = e.target.value;
                                    setNewTitle(next);
                                    if (!slugEdited) {
                                        setNewSlug(slugifyInput(next));
                                    }
                                }}
                                placeholder="e.g. Architecture"
                                autoFocus
                                required
                            />
                        </div>
                        <div className="space-y-1.5">
                            <Label htmlFor="new-term-slug">Slug</Label>
                            <Input
                                id="new-term-slug"
                                value={newSlug}
                                onChange={(e) => {
                                    setSlugEdited(true);
                                    setNewSlug(e.target.value);
                                }}
                                placeholder="architecture"
                                className="font-mono text-[13px]"
                            />
                        </div>
                        {createError && (
                            <p className="text-xs font-medium text-danger" role="alert">
                                {createError}
                            </p>
                        )}
                        <DialogFooter>
                            <Button
                                type="button"
                                variant="secondary"
                                onClick={() => setCreateOpen(false)}
                                className="gap-2"
                            >
                                <span>Cancel</span>
                                <Kbd>Esc</Kbd>
                            </Button>
                            <Button type="submit" disabled={creating || !newTitle.trim()}>
                                Create {taxonomy.singularTitle}
                            </Button>
                        </DialogFooter>
                    </form>
                </DialogContent>
            </Dialog>

            <DeleteTermsDialog
                targets={deleteTargets}
                bulkUrl={taxonomy.bulkUrl}
                site={filters.site}
                onClose={() => setDeleteTargets(NO_TARGETS)}
                onCloseAutoFocus={onDeleteCloseAutoFocus}
                onDeleted={() => {
                    // The opener's row is about to disappear.
                    setDeleteOpener(newButtonRef.current);
                    setDeleteTargets(NO_TARGETS);
                    setRowSelection({});
                    if (deleteFromLayerRef.current) forcePopLayer(deleteFromLayerRef.current);
                    refresh();
                }}
            />
        </StudioLayout>
    );
}

function TermRowMenu({
    term,
    cpPrefix,
    canManage,
    onEdit,
    onDelete,
}: {
    term: TaxonomyTermRow;
    cpPrefix: string;
    canManage: boolean;
    /** Called with the menu button, which outlives the menu item. */
    onEdit: (trigger: HTMLElement | null) => void;
    onDelete: (trigger: HTMLElement | null) => void;
}) {
    const single = term.usedIn.length === 1;
    const triggerRef = React.useRef<HTMLButtonElement | null>(null);
    return (
        <DropdownMenu>
            <DropdownMenuTrigger asChild>
                <button
                    ref={triggerRef}
                    type="button"
                    aria-label={`Actions for ${term.title}`}
                    className="inline-flex h-6 w-6 items-center justify-center rounded-sm text-ink-muted transition-colors hover:bg-subtle hover:text-ink data-[state=open]:bg-subtle data-[state=open]:text-ink cursor-pointer"
                >
                    <MoreHorizontal className="h-4 w-4" aria-hidden="true" />
                </button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end" className="min-w-48">
                <DropdownMenuItem onSelect={() => onEdit(triggerRef.current)} className="gap-2.5">
                    <Pencil className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />
                    {canManage ? 'Edit' : 'View'}
                </DropdownMenuItem>
                {/* A collection table lists one collection, so a term used in several gets a link to each. */}
                {term.usedIn.map((col) => (
                    <DropdownMenuItem
                        key={col.handle}
                        className="gap-2.5"
                        onSelect={() =>
                            router.visit(
                                `${cpPrefix}/collections/${col.handle}?q=${encodeURIComponent(term.slug)}`,
                            )
                        }
                    >
                        <List className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />
                        <span>{single ? 'View entries' : `View entries in ${col.title}`}</span>
                        <span className="ml-auto pl-3 text-xs text-ink-muted tabular-nums">
                            {col.count}
                        </span>
                    </DropdownMenuItem>
                ))}
                <DropdownMenuItem
                    className="gap-2.5"
                    onSelect={() => {
                        void navigator.clipboard?.writeText(term.slug);
                        toast('Copied slug to clipboard');
                    }}
                >
                    <Copy className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />
                    Copy slug
                </DropdownMenuItem>
                {canManage && (
                    <>
                        <DropdownMenuSeparator />
                        <DropdownMenuItem
                            onSelect={() => onDelete(triggerRef.current)}
                            destructive
                            className="gap-2.5"
                        >
                            <Trash2 className="h-3.5 w-3.5" aria-hidden="true" />
                            Delete
                        </DropdownMenuItem>
                    </>
                )}
            </DropdownMenuContent>
        </DropdownMenu>
    );
}
