import * as React from 'react';
import { Head, Link, usePage } from '@inertiajs/react';
import { Plus, Search, Tag, Tags, X } from 'lucide-react';
import { AiIcon } from '@/components/icons/AiIcon';
import { CreateTaxonomyDialog } from '@/components/taxonomies/CreateTaxonomyDialog';
import { defaultTaxonomyRoute, pluralize } from '@/components/taxonomies/shared';
import { Button } from '@/components/ui/button';
import { useReturnFocus } from '@/hooks/useReturnFocus';
import { StudioLayout } from '@/layouts/StudioLayout';
import { collectionIcon } from '@/lib/collectionIcon';
import { resolveCpPrefixFromDom, sanitizeRelativeCpPrefix } from '@/lib/csrf';
import { cn } from '@/lib/utils';
import type { TaxonomyCollectionOption, TaxonomyListRow } from '@/types/blueprint';
import type { SharedPageProps } from '@/types/inertia';

export interface TaxonomiesListProps {
    taxonomies: TaxonomyListRow[];
    totalCount: number;
    filters?: { q?: string };
    canCreate: boolean;
    createUrl: string;
    collectionOptions: TaxonomyCollectionOption[];
}

const ROW_ACTION =
    'inline-flex h-[26px] items-center gap-1 rounded-sm px-2 text-[12.5px] font-medium text-ink-secondary transition-colors hover:bg-border/70 hover:text-ink focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-border-focus';

/**
 * Taxonomies index (`GET /cp/taxonomies`), translating Paraframe frames:
 * - `frame:piw1ezj7qo` (index: filter field, usage, `New term` and `Configure` row actions)
 * - `frame:lm573eacke` (Create taxonomy dialog)
 * - `frame:hmsvpekphc` (no taxonomies yet)
 */
export default function TaxonomiesList({
    taxonomies,
    totalCount,
    filters,
    canCreate,
    createUrl,
    collectionOptions,
}: TaxonomiesListProps) {
    const page = usePage<SharedPageProps>();
    const cpPrefix = page.props.brand?.cpPrefix
        ? sanitizeRelativeCpPrefix(page.props.brand.cpPrefix)
        : resolveCpPrefixFromDom();
    const [search, setSearch] = React.useState(filters?.q ?? '');
    const [createOpen, setCreateOpen] = React.useState(false);

    const { setOpener, onCloseAutoFocus } = useReturnFocus();
    const openCreate = (event: React.MouseEvent<HTMLElement>) => {
        setOpener(event.currentTarget);
        setCreateOpen(true);
    };

    React.useEffect(() => {
        setSearch(filters?.q ?? '');
    }, [filters?.q]);

    const query = search.trim().toLowerCase();
    const visible = React.useMemo(
        () =>
            query
                ? taxonomies.filter((tax) =>
                      [
                          tax.title,
                          tax.handle,
                          tax.sourcePath,
                          tax.route ?? defaultTaxonomyRoute(tax.handle),
                          ...tax.collections.map((c) => c.title),
                      ].some((value) => value.toLowerCase().includes(query)),
                  )
                : taxonomies,
        [query, taxonomies],
    );
    const isEmpty = totalCount === 0;

    return (
        <StudioLayout
            activeSection="taxonomies"
            breadcrumbs={[{ label: 'Taxonomies' }]}
            mobileAction={
                !isEmpty && canCreate ? (
                    <Button
                        type="button"
                        size="icon"
                        onClick={openCreate}
                        aria-label="New Taxonomy"
                    >
                        <Plus className="h-4 w-4" strokeWidth={2} aria-hidden="true" />
                    </Button>
                ) : undefined
            }
            contentClassName="px-4 pb-24 pt-5 lg:px-8 lg:pb-24 lg:pt-7"
        >
            <Head title="Taxonomies" />

            <div className="mx-auto max-w-[1200px]">
                <div className="flex flex-wrap items-end justify-between gap-4 pb-6">
                    <div className="min-w-0">
                        <div className="text-[11px] font-medium uppercase tracking-[0.6px] text-ink-muted">
                            Content
                        </div>
                        <div className="mt-1.5 flex items-baseline gap-3">
                            <h1 className="text-[26px] font-semibold leading-tight tracking-[-0.025em] text-ink lg:text-[30px]">
                                Taxonomies
                            </h1>
                            <span className="text-sm font-normal text-ink-muted tabular-nums">
                                {pluralize(totalCount, 'taxonomy', 'taxonomies')}
                            </span>
                        </div>
                    </div>
                    {!isEmpty && canCreate && (
                        <Button
                            type="button"
                            onClick={openCreate}
                            className="hidden gap-1.5 sm:inline-flex"
                        >
                            <Plus className="h-4 w-4" strokeWidth={2} aria-hidden="true" />
                            <span>New Taxonomy</span>
                        </Button>
                    )}
                </div>

                {isEmpty ? (
                    <div className="flex min-h-[480px] flex-col items-center justify-center rounded-xl border border-border bg-surface px-6 py-16 text-center shadow-xs">
                        <div className="grid h-11 w-11 place-items-center rounded-md border border-border bg-subtle text-ink-muted">
                            <Tags className="h-5 w-5" strokeWidth={1.75} aria-hidden="true" />
                        </div>
                        <h2 className="mt-4 text-base font-semibold text-ink">No taxonomies yet.</h2>
                        <p className="mt-1.5 max-w-[260px] text-sm leading-relaxed text-ink-secondary">
                            {canCreate
                                ? 'Create a taxonomy to group related entries, such as by tag or topic.'
                                : 'Taxonomies group related entries, such as by tag or topic.'}
                        </p>
                        {canCreate && (
                            <Button
                                type="button"
                                onClick={openCreate}
                                className="mt-5 gap-1.5"
                            >
                                <Plus className="h-4 w-4" strokeWidth={2} aria-hidden="true" />
                                <span>New Taxonomy</span>
                            </Button>
                        )}
                        <div className="mt-4 inline-flex items-center gap-1.5 font-mono text-xs text-ink-muted">
                            <AiIcon
                                className="h-3.5 w-3.5 text-ai"
                                strokeWidth={1.75}
                                aria-hidden="true"
                            />
                            <span>
                                or ask an agent: <span className="text-ai">create_taxonomy</span>
                            </span>
                        </div>
                    </div>
                ) : (
                    <>
                        <div className="relative mb-3 w-full sm:w-[280px]">
                            <Search
                                className="pointer-events-none absolute left-2.5 top-1/2 h-[15px] w-[15px] -translate-y-1/2 text-ink-muted"
                                strokeWidth={1.75}
                                aria-hidden="true"
                            />
                            <input
                                type="search"
                                value={search}
                                onChange={(e) => setSearch(e.target.value)}
                                placeholder="Filter taxonomies…"
                                aria-label="Filter taxonomies"
                                className="h-8 w-full rounded-sm border border-border bg-surface pl-8 pr-7 text-[13px] text-ink placeholder:text-ink-muted transition-colors focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-border-focus"
                            />
                            {search && (
                                <button
                                    type="button"
                                    onClick={() => setSearch('')}
                                    aria-label="Clear filter"
                                    className="absolute right-2 top-1/2 -translate-y-1/2 text-ink-muted hover:text-ink cursor-pointer"
                                >
                                    <X className="h-3.5 w-3.5" aria-hidden="true" />
                                </button>
                            )}
                        </div>

                        {visible.length === 0 ? (
                            <div className="flex min-h-[220px] flex-col items-center justify-center rounded-xl border border-border bg-surface px-6 py-12 text-center shadow-xs">
                                <p className="text-sm text-ink-secondary">
                                    No taxonomies match “{search.trim()}”.
                                </p>
                                <Button
                                    type="button"
                                    variant="outline"
                                    size="sm"
                                    onClick={() => setSearch('')}
                                    className="mt-3"
                                >
                                    Clear filter
                                </Button>
                            </div>
                        ) : (
                            <>
                                <div className="hidden overflow-x-auto rounded-xl border border-border bg-surface shadow-xs lg:block">
                                    <table className="w-full min-w-[960px] table-fixed border-collapse text-[13px]">
                                        <colgroup>
                                            <col />
                                            <col className="w-[164px]" />
                                            <col className="w-[22%]" />
                                            <col className="w-[88px]" />
                                            <col className="w-[96px]" />
                                            <col className="w-[88px]" />
                                            <col className="w-[196px]" />
                                        </colgroup>
                                        <thead>
                                            <tr className="h-[34px] border-b border-border bg-canvas text-left text-[11px] font-medium uppercase tracking-[0.6px] text-ink-muted">
                                                <th className="pl-[42px] pr-2.5 font-medium">
                                                    Taxonomy
                                                </th>
                                                <th className="px-2.5 font-medium">Route</th>
                                                <th className="px-2.5 font-medium">Used by</th>
                                                <th className="px-2.5 text-right font-medium">
                                                    Terms
                                                </th>
                                                <th className="px-2.5 text-right font-medium">
                                                    Entries
                                                </th>
                                                <th className="px-2.5 text-right font-medium">
                                                    Updated
                                                </th>
                                                <th className="px-2.5 text-right font-medium">
                                                    <span className="sr-only">Actions</span>
                                                </th>
                                            </tr>
                                        </thead>
                                        <tbody>
                                            {visible.map((tax) => (
                                                <tr
                                                    key={tax.handle}
                                                    className="h-10 border-b border-border/70 transition-colors last:border-b-0 hover:bg-subtle/60"
                                                >
                                                    <td className="truncate pl-4 pr-2.5">
                                                        <Link
                                                            href={tax.indexUrl}
                                                            className="group flex items-center gap-2.5 rounded-sm focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-border-focus"
                                                        >
                                                            <Tag
                                                                className="h-4 w-4 shrink-0 text-ink-muted transition-colors group-hover:text-ink"
                                                                strokeWidth={1.75}
                                                                aria-hidden="true"
                                                            />
                                                            <span className="max-w-[65%] shrink-0 truncate font-semibold text-ink group-hover:underline group-hover:decoration-signal-strong group-hover:underline-offset-[3px]">
                                                                {tax.title}
                                                            </span>
                                                            <code className="min-w-0 truncate font-mono text-[11.5px] text-ink-muted">
                                                                {tax.sourcePath}
                                                            </code>
                                                        </Link>
                                                    </td>
                                                    <td className="truncate px-2.5">
                                                        <RoutePill taxonomy={tax} />
                                                    </td>
                                                    <td className="px-2.5">
                                                        <CollectionChips
                                                            collections={tax.collections}
                                                            cpPrefix={cpPrefix}
                                                        />
                                                    </td>
                                                    <CountCell
                                                        count={tax.termCount}
                                                        one="term"
                                                        many="terms"
                                                    />
                                                    <CountCell
                                                        count={tax.entryCount}
                                                        one="entry"
                                                        many="entries"
                                                    />
                                                    <td className="whitespace-nowrap px-2.5 text-right font-mono text-xs text-ink-muted tabular-nums">
                                                        {tax.updatedLabel}
                                                    </td>
                                                    <td className="whitespace-nowrap pl-2 pr-3">
                                                        <div className="flex items-center justify-end gap-0.5">
                                                            {tax.canManage && (
                                                                <Link
                                                                    href={`${tax.indexUrl}?new=1`}
                                                                    aria-label={`New term in ${tax.title}`}
                                                                    className={ROW_ACTION}
                                                                >
                                                                    <Plus
                                                                        className="h-3.5 w-3.5"
                                                                        strokeWidth={1.75}
                                                                        aria-hidden="true"
                                                                    />
                                                                    <span>New term</span>
                                                                </Link>
                                                            )}
                                                            {tax.canConfigure && (
                                                                <Link
                                                                    href={`${tax.indexUrl}?configure=1`}
                                                                    aria-label={`Configure ${tax.title}`}
                                                                    className={ROW_ACTION}
                                                                >
                                                                    Configure
                                                                </Link>
                                                            )}
                                                        </div>
                                                    </td>
                                                </tr>
                                            ))}
                                        </tbody>
                                    </table>
                                </div>

                                <div className="divide-y divide-border overflow-hidden rounded-xl border border-border bg-surface shadow-xs lg:hidden">
                                    {visible.map((tax) => (
                                        <div key={tax.handle} className="p-3.5">
                                            <div className="flex items-start justify-between gap-3">
                                                <Link
                                                    href={tax.indexUrl}
                                                    className="flex min-w-0 items-center gap-2.5"
                                                >
                                                    <Tag
                                                        className="h-4 w-4 shrink-0 text-ink-muted"
                                                        strokeWidth={1.75}
                                                        aria-hidden="true"
                                                    />
                                                    <span className="min-w-0">
                                                        <span className="block truncate text-sm font-semibold text-ink">
                                                            {tax.title}
                                                        </span>
                                                        <span className="block truncate font-mono text-[11.5px] text-ink-muted">
                                                            {tax.sourcePath}
                                                        </span>
                                                    </span>
                                                </Link>
                                                <span className="shrink-0 text-right text-xs text-ink-secondary tabular-nums">
                                                    <span className="block font-medium text-ink">
                                                        {pluralize(tax.termCount, 'term', 'terms')}
                                                    </span>
                                                    {pluralize(tax.entryCount, 'entry', 'entries')}
                                                </span>
                                            </div>
                                            <div className="mt-2.5 flex flex-wrap items-center gap-2">
                                                <RoutePill taxonomy={tax} />
                                                <CollectionChips
                                                    collections={tax.collections}
                                                    cpPrefix={cpPrefix}
                                                />
                                                <span className="ml-auto font-mono text-[11px] text-ink-muted tabular-nums">
                                                    {tax.updatedLabel}
                                                </span>
                                            </div>
                                            {(tax.canManage || tax.canConfigure) && (
                                                <div className="mt-3 flex items-center gap-2 border-t border-border/60 pt-2.5">
                                                    {tax.canManage && (
                                                        <Link
                                                            href={`${tax.indexUrl}?new=1`}
                                                            aria-label={`New term in ${tax.title}`}
                                                            className="inline-flex h-7 items-center gap-1 rounded-sm border border-border bg-surface px-2.5 text-xs font-medium text-ink"
                                                        >
                                                            <Plus
                                                                className="h-3.5 w-3.5"
                                                                aria-hidden="true"
                                                            />
                                                            New term
                                                        </Link>
                                                    )}
                                                    {tax.canConfigure && (
                                                        <Link
                                                            href={`${tax.indexUrl}?configure=1`}
                                                            aria-label={`Configure ${tax.title}`}
                                                            className="ml-auto inline-flex h-7 items-center rounded-sm px-2 text-xs font-medium text-ink-secondary hover:text-ink"
                                                        >
                                                            Configure
                                                        </Link>
                                                    )}
                                                </div>
                                            )}
                                        </div>
                                    ))}
                                </div>
                            </>
                        )}
                    </>
                )}
            </div>

            {createOpen && (
                <CreateTaxonomyDialog
                    createUrl={createUrl}
                    cpPrefix={cpPrefix}
                    collectionOptions={collectionOptions}
                    onClose={() => setCreateOpen(false)}
                    onCloseAutoFocus={onCloseAutoFocus}
                />
            )}
        </StudioLayout>
    );
}

function RoutePill({ taxonomy }: { taxonomy: TaxonomyListRow }) {
    if (taxonomy.route) {
        return (
            <span className="inline-block max-w-full truncate rounded-sm border border-border bg-subtle px-2 py-0.5 align-middle font-mono text-[11.5px] leading-4 text-ink-secondary">
                {taxonomy.route}
            </span>
        );
    }
    return (
        <span
            title="Default route"
            className="inline-block max-w-full truncate rounded-sm border border-transparent px-2 py-0.5 align-middle font-mono text-[11.5px] leading-4 text-ink-muted"
        >
            {defaultTaxonomyRoute(taxonomy.handle)}
            <span className="sr-only"> (default)</span>
        </span>
    );
}

function CollectionChips({
    collections,
    cpPrefix,
}: {
    collections: TaxonomyCollectionOption[];
    cpPrefix: string;
}) {
    if (collections.length === 0) {
        return <span className="text-xs text-ink-muted">Not used yet</span>;
    }
    const shown = collections.length > 3 ? collections.slice(0, 2) : collections;
    const hidden = collections.slice(shown.length);
    return (
        <span className="flex min-w-0 items-center gap-1.5">
            {shown.map((col) => {
                const Icon = collectionIcon(col.handle);
                return (
                    <Link
                        key={col.handle}
                        href={`${cpPrefix}/collections/${col.handle}`}
                        className="inline-flex min-w-0 items-center gap-1 rounded-sm border border-border bg-subtle px-2 py-0.5 text-xs font-medium text-ink-secondary transition-colors hover:border-border-strong hover:text-ink"
                    >
                        <Icon className="h-3 w-3 shrink-0 text-ink-muted" aria-hidden="true" />
                        <span className="truncate">{col.title}</span>
                    </Link>
                );
            })}
            {hidden.length > 0 && (
                <span
                    title={hidden.map((c) => c.title).join(', ')}
                    className="shrink-0 text-xs text-ink-muted tabular-nums"
                >
                    +{hidden.length}
                    <span className="sr-only"> more: {hidden.map((c) => c.title).join(', ')}</span>
                </span>
            )}
        </span>
    );
}

function CountCell({ count, one, many }: { count: number; one: string; many: string }) {
    return (
        <td
            className={cn(
                'whitespace-nowrap px-2.5 text-right tabular-nums',
                count === 0 ? 'text-ink-muted' : 'text-ink',
            )}
        >
            {pluralize(count, one, many)}
        </td>
    );
}
