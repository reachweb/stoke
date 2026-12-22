import * as React from 'react';
import { Head, Link, router, usePage } from '@inertiajs/react';
import {
    AlertCircle,
    BookOpen,
    Calendar,
    FileText,
    Files,
    Home,
    Layers,
    ListTree,
    Mail,
    Plus,
    ScrollText,
    Search,
    Sparkles,
    Users,
    X,
} from 'lucide-react';
import { toast } from 'sonner';
import { Button } from '@/components/ui/button';
import {
    Dialog,
    DialogContent,
    DialogDescription,
    DialogHeader,
    DialogTitle,
} from '@/components/ui/dialog';
import { Input } from '@/components/ui/input';
import { Kbd } from '@/components/ui/kbd';
import { Label } from '@/components/ui/label';
import { Switch } from '@/components/ui/switch';
import { StudioLayout } from '@/layouts/StudioLayout';
import { buildJsonHeaders, cpFetch, resolveCpPrefixFromDom, sanitizeRelativeCpPrefix } from '@/lib/csrf';
import { precognitiveValidate } from '@/lib/precognition';
import { cn } from '@/lib/utils';
import type { SharedPageProps } from '@/types/inertia';

export interface CollectionIndexRow {
    handle: string;
    title: string;
    sourcePath: string;
    route: string | null;
    dated: boolean;
    structured: boolean;
    blueprintHandle: string;
    blueprintKey?: string | null;
    blueprintIcon?: string | null;
    entryCount: number;
    updatedAt?: string | null;
    updatedLabel: string;
    indexUrl: string;
    createUrl: string;
    treeUrl?: string | null;
    configureUrl: string;
    canCreateEntry: boolean;
    canConfigure: boolean;
}

export interface CollectionsIndexProps {
    collections: CollectionIndexRow[];
    totalCount: number;
    filters?: {
        q?: string;
        mode?: string;
    };
    canCreate: boolean;
    createUrl: string;
}

type ModeFilter = 'all' | 'dated' | 'structured' | 'unrouted';

const MODE_OPTIONS: ReadonlyArray<{ value: ModeFilter; label: string }> = [
    { value: 'all', label: 'All' },
    { value: 'dated', label: 'Dated' },
    { value: 'structured', label: 'Structured' },
    { value: 'unrouted', label: 'Unrouted' },
];

function slugifyCollectionHandle(input: string): string {
    return input
        .toLowerCase()
        .trim()
        .replace(/[^a-z0-9]+/g, '_')
        .replace(/^_+|_+$/g, '')
        .slice(0, 64);
}

function collectionIcon(col: CollectionIndexRow) {
    const icon = col.blueprintIcon?.toLowerCase().trim() ?? '';
    const handle = col.handle.toLowerCase();

    if (icon === 'book-open' || handle === 'docs' || handle === 'documentation') return BookOpen;
    if (icon === 'users' || handle === 'authors' || handle === 'people' || handle === 'team')
        return Users;
    if (icon === 'scroll-text' || handle === 'changelog' || handle === 'releases')
        return ScrollText;
    if (icon === 'mail' || handle === 'newsletters' || handle === 'newsletter') return Mail;
    if (icon === 'home' || handle === 'home') return Home;
    if (icon === 'files' || handle === 'pages' || col.structured) return Files;
    return FileText;
}

function normalizeModeFilter(raw?: string): ModeFilter {
    if (raw === 'dated' || raw === 'structured' || raw === 'unrouted') return raw;
    return 'all';
}

/**
 * Collections Index page (`GET /cp/collections`), translating Paraframe frames:
 * - `frame:zt9mxoc1nm` (Collections index, 6 collections, filter bar, row actions)
 * - `frame:x6y7t4if0l` (Create collection dialog, 480px, 12px radius, switches)
 * - `frame:08wwm4pca2` (Empty collections state with centered CTA and agent hint)
 */
export default function CollectionsIndex({
    collections,
    totalCount,
    filters,
    canCreate,
    createUrl,
}: CollectionsIndexProps) {
    const page = usePage<SharedPageProps>();
    const cpPrefix = page.props.brand?.cpPrefix
        ? sanitizeRelativeCpPrefix(page.props.brand.cpPrefix)
        : resolveCpPrefixFromDom();

    const [search, setSearch] = React.useState(filters?.q ?? '');
    const [modeFilter, setModeFilter] = React.useState<ModeFilter>(() =>
        normalizeModeFilter(filters?.mode),
    );

    React.useEffect(() => {
        setSearch(filters?.q ?? '');
        setModeFilter(normalizeModeFilter(filters?.mode));
    }, [filters?.q, filters?.mode]);

    // Create collection dialog state (`frame:x6y7t4if0l`)
    const [createOpen, setCreateOpen] = React.useState(false);
    const [title, setTitle] = React.useState('');
    const [handle, setHandle] = React.useState('');
    const [handleTouched, setHandleTouched] = React.useState(false);
    const [routePattern, setRoutePattern] = React.useState('');
    const [routeTouched, setRouteTouched] = React.useState(false);
    const [dated, setDated] = React.useState(false);
    const [structured, setStructured] = React.useState(false);
    const [creating, setCreating] = React.useState(false);
    const [fieldErrors, setFieldErrors] = React.useState<Record<string, string>>({});
    const precogAbortRef = React.useRef<AbortController | null>(null);

    React.useEffect(() => {
        return () => {
            precogAbortRef.current?.abort();
        };
    }, []);

    const resetDialog = React.useCallback(() => {
        precogAbortRef.current?.abort();
        precogAbortRef.current = null;
        setTitle('');
        setHandle('');
        setHandleTouched(false);
        setRoutePattern('');
        setRouteTouched(false);
        setDated(false);
        setStructured(false);
        setFieldErrors({});
        setCreating(false);
    }, []);

    const openCreateDialog = React.useCallback(() => {
        resetDialog();
        setCreateOpen(true);
    }, [resetDialog]);

    const handleDialogOpenChange = React.useCallback(
        (open: boolean) => {
            if (!open) {
                precogAbortRef.current?.abort();
                precogAbortRef.current = null;
            }
            setCreateOpen(open);
        },
        [],
    );

    const clearFieldError = React.useCallback((field: string) => {
        setFieldErrors((prev) => {
            if (!(field in prev)) return prev;
            const next = { ...prev };
            delete next[field];
            return next;
        });
    }, []);

    const handleTitleChange = (value: string) => {
        setTitle(value);
        clearFieldError('title');
        if (!handleTouched) {
            const generated = slugifyCollectionHandle(value);
            setHandle(generated);
            clearFieldError('handle');
            if (!routeTouched) {
                setRoutePattern(generated ? `/${generated}/{slug}` : '');
                clearFieldError('route');
            }
        }
    };

    const handleHandleChange = (value: string) => {
        setHandleTouched(true);
        const normalized = value.toLowerCase().replace(/[^a-z0-9_]/g, '');
        setHandle(normalized);
        clearFieldError('handle');
        if (!routeTouched) {
            setRoutePattern(normalized ? `/${normalized}/{slug}` : '');
            clearFieldError('route');
        }
    };

    const handleRouteChange = (value: string) => {
        setRouteTouched(true);
        setRoutePattern(value);
        clearFieldError('route');
    };

    const validateFieldOnBlur = React.useCallback(
        (field: 'handle' | 'route') => {
            if (creating) return;
            const value = field === 'handle' ? handle.trim() : routePattern.trim();
            if (!value) {
                clearFieldError(field);
                return;
            }

            precogAbortRef.current?.abort();
            const controller = new AbortController();
            precogAbortRef.current = controller;

            void precognitiveValidate({
                url: createUrl,
                method: 'POST',
                payload: {
                    title: title.trim() || 'Collection',
                    handle: handle.trim(),
                    route: routePattern.trim() || null,
                    dated,
                    structured,
                },
                validateOnly: [field],
                signal: controller.signal,
                cpPrefix,
            })
                .then((res) => {
                    if (controller.signal.aborted || precogAbortRef.current !== controller) return;
                    if (res.ok) {
                        clearFieldError(field);
                    } else if (res.status === 422) {
                        const msg = res.errors[field];
                        if (msg) {
                            setFieldErrors((prev) => ({ ...prev, [field]: msg }));
                        } else {
                            clearFieldError(field);
                        }
                    }
                })
                .catch(() => {})
                .finally(() => {
                    if (precogAbortRef.current === controller) {
                        precogAbortRef.current = null;
                    }
                });
        },
        [clearFieldError, cpPrefix, createUrl, creating, dated, handle, routePattern, structured, title],
    );

    const handleCreateSubmit = async (event: React.FormEvent) => {
        event.preventDefault();
        if (creating) return;

        precogAbortRef.current?.abort();
        precogAbortRef.current = null;

        const trimmedTitle = title.trim();
        const trimmedHandle = handle.trim().toLowerCase();
        const trimmedRoute = routePattern.trim();

        const localErrors: Record<string, string> = {};
        if (!trimmedTitle) {
            localErrors.title = 'Title is required.';
        }
        if (!trimmedHandle || !/^[a-z0-9_]+$/.test(trimmedHandle)) {
            localErrors.handle =
                'Handle must contain only lowercase letters, digits, and underscores.';
        }
        if (Object.keys(localErrors).length > 0) {
            setFieldErrors(localErrors);
            return;
        }

        setCreating(true);
        setFieldErrors({});
        try {
            const response = await cpFetch(
                createUrl,
                {
                    method: 'POST',
                    credentials: 'same-origin',
                    headers: buildJsonHeaders(),
                    body: JSON.stringify({
                        title: trimmedTitle,
                        handle: trimmedHandle,
                        route: trimmedRoute || null,
                        dated,
                        structured,
                    }),
                },
                { cpPrefix },
            );

            const body = (await response.json().catch(() => ({}))) as {
                ok?: boolean;
                indexUrl?: string;
                message?: string;
                errors?: Record<string, string | string[]>;
            };

            if (!response.ok) {
                const nextErrors: Record<string, string> = {};
                if (body.errors && typeof body.errors === 'object') {
                    for (const [key, val] of Object.entries(body.errors)) {
                        const msg = Array.isArray(val) ? val[0] : val;
                        if (typeof msg === 'string' && msg.trim()) {
                            nextErrors[key] = msg;
                        }
                    }
                }
                if (Object.keys(nextErrors).length > 0) {
                    setFieldErrors(nextErrors);
                } else {
                    const fallback = body.message || 'Could not create collection.';
                    setFieldErrors({ form: fallback });
                    toast.error(fallback);
                }
                return;
            }

            setCreateOpen(false);
            toast.success(body.message || `Created collection "${trimmedTitle}".`);
            router.visit(body.indexUrl || `${cpPrefix}/collections/${trimmedHandle}`);
        } catch {
            toast.error('Network error while creating collection.');
        } finally {
            setCreating(false);
        }
    };

    const qLower = search.trim().toLowerCase();
    const filteredCollections = React.useMemo(() => {
        return collections.filter((col) => {
            if (modeFilter === 'dated' && !col.dated) return false;
            if (modeFilter === 'structured' && !col.structured) return false;
            if (modeFilter === 'unrouted' && col.route !== null) return false;
            if (!qLower) return true;
            return (
                col.title.toLowerCase().includes(qLower) ||
                col.handle.toLowerCase().includes(qLower) ||
                col.sourcePath.toLowerCase().includes(qLower) ||
                col.blueprintHandle.toLowerCase().includes(qLower) ||
                (col.route?.toLowerCase().includes(qLower) ?? false)
            );
        });
    }, [collections, modeFilter, qLower]);

    const isEmptySite = totalCount === 0;
    const hasAnyStructured = collections.some((c) => c.structured);

    return (
        <StudioLayout
            activeSection="collections"
            breadcrumbs={[{ label: 'Collections' }]}
            mobileAction={
                !isEmptySite && canCreate ? (
                    <Button
                        type="button"
                        size="icon"
                        onClick={openCreateDialog}
                        aria-label="New Collection"
                    >
                        <Plus className="h-4 w-4" strokeWidth={2} aria-hidden="true" />
                    </Button>
                ) : undefined
            }
            contentClassName="px-4 pb-24 pt-5 lg:px-8 lg:pb-24 lg:pt-7"
        >
            <Head title="Collections" />

            <div className="mx-auto max-w-[1200px]">
                {/* Page Header (`frame:zt9mxoc1nm`, `frame:08wwm4pca2`) */}
                <div className="flex flex-wrap items-end justify-between gap-4 pb-6">
                    <div className="min-w-0">
                        <div className="text-[11px] font-medium uppercase tracking-[0.6px] text-ink-muted">
                            Content
                        </div>
                        <div className="mt-1.5 flex items-baseline gap-3">
                            <h1 className="text-[26px] font-semibold leading-tight tracking-[-0.025em] text-ink lg:text-[30px]">
                                Collections
                            </h1>
                            <span className="text-sm font-normal text-ink-muted tabular-nums">
                                {totalCount} {totalCount === 1 ? 'collection' : 'collections'}
                            </span>
                        </div>
                    </div>

                    {!isEmptySite && canCreate && (
                        <Button
                            type="button"
                            onClick={openCreateDialog}
                            className="hidden gap-1.5 sm:inline-flex"
                        >
                            <Plus className="h-4 w-4" strokeWidth={2} aria-hidden="true" />
                            <span>New Collection</span>
                        </Button>
                    )}
                </div>

                {/* Empty Collections State (`frame:08wwm4pca2`) */}
                {isEmptySite ? (
                    <div className="flex min-h-[480px] flex-col items-center justify-center rounded-xl border border-border bg-surface px-6 py-16 text-center shadow-xs">
                        <div className="grid h-11 w-11 place-items-center rounded-md border border-border bg-subtle text-ink-muted">
                            <Layers className="h-5 w-5" strokeWidth={1.75} aria-hidden="true" />
                        </div>
                        <h2 className="mt-4 text-base font-semibold text-ink">
                            No collections yet.
                        </h2>
                        <p className="mt-1.5 max-w-md text-sm leading-relaxed text-ink-secondary">
                            Create a collection to store Markdown entries under{' '}
                            <code className="rounded-sm border border-border bg-subtle px-1.5 py-0.5 font-mono text-xs text-ink">
                                content/collections/
                            </code>
                            .
                        </p>
                        {canCreate && (
                            <Button
                                type="button"
                                onClick={openCreateDialog}
                                className="mt-5 gap-1.5"
                            >
                                <Plus className="h-4 w-4" strokeWidth={2} aria-hidden="true" />
                                <span>New Collection</span>
                            </Button>
                        )}
                        <div className="mt-4 inline-flex items-center gap-1.5 font-mono text-xs text-ink-muted">
                            <Sparkles
                                className="h-3.5 w-3.5 text-ai"
                                strokeWidth={1.75}
                                aria-hidden="true"
                            />
                            <span>
                                or ask an agent:{' '}
                                <span className="text-ai">create_collection</span>
                            </span>
                        </div>
                    </div>
                ) : (
                    <>
                        {/* Compact Filter Bar (`frame:zt9mxoc1nm`) */}
                        <div className="mb-3 flex flex-wrap items-center gap-2">
                            <div className="relative w-full sm:w-[280px]">
                                <Search
                                    className="pointer-events-none absolute left-2.5 top-1/2 h-[15px] w-[15px] -translate-y-1/2 text-ink-muted"
                                    strokeWidth={1.75}
                                    aria-hidden="true"
                                />
                                <input
                                    type="search"
                                    value={search}
                                    onChange={(e) => setSearch(e.target.value)}
                                    placeholder="Filter collections…"
                                    aria-label="Filter collections"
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

                            <div
                                role="group"
                                aria-label="Filter collections by mode"
                                className="inline-flex rounded-md border border-border bg-subtle p-0.5"
                            >
                                {MODE_OPTIONS.map((opt) => {
                                    const selected = modeFilter === opt.value;
                                    return (
                                        <button
                                            key={opt.value}
                                            type="button"
                                            aria-pressed={selected}
                                            onClick={() => setModeFilter(opt.value)}
                                            className={cn(
                                                'inline-flex h-[26px] items-center rounded-[5px] px-3 text-[13px] transition-colors cursor-pointer focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-border-focus',
                                                selected
                                                    ? 'bg-surface font-medium text-ink shadow-xs'
                                                    : 'text-ink-secondary hover:text-ink',
                                            )}
                                        >
                                            {opt.label}
                                        </button>
                                    );
                                })}
                            </div>
                        </div>

                        {/* Collections Surface Table (`frame:zt9mxoc1nm`) */}
                        {filteredCollections.length === 0 ? (
                            <div className="flex min-h-[220px] flex-col items-center justify-center rounded-xl border border-border bg-surface px-6 py-12 text-center shadow-xs">
                                <p className="text-sm text-ink-secondary">
                                    No collections match the current filter.
                                </p>
                                <Button
                                    type="button"
                                    variant="outline"
                                    size="sm"
                                    onClick={() => {
                                        setSearch('');
                                        setModeFilter('all');
                                    }}
                                    className="mt-3"
                                >
                                    Clear filters
                                </Button>
                            </div>
                        ) : (
                            <>
                                {/* Desktop Compact Table (`>=1024px`) */}
                                <div className="hidden overflow-x-auto rounded-xl border border-border bg-surface shadow-xs lg:block">
                                    <table className="w-full min-w-[940px] table-fixed border-collapse text-[13px]">
                                        <colgroup>
                                            <col />
                                            <col className="w-[20%]" />
                                            <col className="w-[130px]" />
                                            <col className="w-[92px]" />
                                            <col className="w-[84px]" />
                                            <col className="w-[80px]" />
                                            <col
                                                className={
                                                    hasAnyStructured ? 'w-[184px]' : 'w-[156px]'
                                                }
                                            />
                                        </colgroup>
                                        <thead>
                                            <tr className="h-[34px] border-b border-border bg-canvas text-left text-[11px] font-medium uppercase tracking-[0.6px] text-ink-muted">
                                                <th className="pl-[42px] pr-2.5 font-medium">
                                                    Collection
                                                </th>
                                                <th className="px-2.5 font-medium">Route</th>
                                                <th className="px-2.5 font-medium">Mode</th>
                                                <th className="px-2.5 font-medium">Blueprint</th>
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
                                            {filteredCollections.map((col) => {
                                                const Icon = collectionIcon(col);
                                                return (
                                                    <tr
                                                        key={col.handle}
                                                        className="h-10 border-b border-border/70 transition-colors last:border-b-0 hover:bg-subtle/60"
                                                    >
                                                        <td className="truncate pl-4 pr-2.5">
                                                            <Link
                                                                href={col.indexUrl}
                                                                className="group flex items-center gap-2.5 rounded-sm focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-border-focus"
                                                            >
                                                                <Icon
                                                                    className="h-4 w-4 shrink-0 text-ink-muted transition-colors group-hover:text-ink"
                                                                    strokeWidth={1.75}
                                                                    aria-hidden="true"
                                                                />
                                                                <span className="max-w-[65%] shrink-0 truncate font-semibold text-ink group-hover:underline group-hover:decoration-signal-strong group-hover:underline-offset-[3px]">
                                                                    {col.title}
                                                                </span>
                                                                <code className="min-w-0 truncate font-mono text-[11.5px] text-ink-muted">
                                                                    {col.sourcePath}
                                                                </code>
                                                            </Link>
                                                        </td>
                                                        <td className="truncate px-2.5">
                                                            {col.route ? (
                                                                <span className="inline-flex max-w-full items-center truncate rounded-sm border border-border bg-subtle px-2 py-0.5 font-mono text-[11.5px] leading-4 text-ink-secondary">
                                                                    {col.route}
                                                                </span>
                                                            ) : (
                                                                <span className="text-ink-muted">
                                                                    No public route
                                                                </span>
                                                            )}
                                                        </td>
                                                        <td className="truncate px-2.5">
                                                            {col.dated && col.structured ? (
                                                                <span className="inline-flex items-center gap-1.5 text-[12.5px] text-ink-secondary">
                                                                    <ListTree
                                                                        className="h-3.5 w-3.5 shrink-0 text-ink-muted"
                                                                        strokeWidth={1.75}
                                                                        aria-hidden="true"
                                                                    />
                                                                    <span>Dated · Tree</span>
                                                                </span>
                                                            ) : col.structured ? (
                                                                <span className="inline-flex items-center gap-1.5 text-[12.5px] text-ink-secondary">
                                                                    <ListTree
                                                                        className="h-3.5 w-3.5 shrink-0 text-ink-muted"
                                                                        strokeWidth={1.75}
                                                                        aria-hidden="true"
                                                                    />
                                                                    <span>Structured tree</span>
                                                                </span>
                                                            ) : col.dated ? (
                                                                <span className="inline-flex items-center gap-1.5 text-[12.5px] text-ink-secondary">
                                                                    <Calendar
                                                                        className="h-3.5 w-3.5 shrink-0 text-ink-muted"
                                                                        strokeWidth={1.75}
                                                                        aria-hidden="true"
                                                                    />
                                                                    <span>Dated</span>
                                                                </span>
                                                            ) : (
                                                                <span className="text-ink-muted">
                                                                    –
                                                                </span>
                                                            )}
                                                        </td>
                                                        <td className="truncate px-2.5">
                                                            <span className="font-mono text-xs text-ink-secondary">
                                                                {col.blueprintHandle}
                                                            </span>
                                                        </td>
                                                        <td
                                                            className={cn(
                                                                'whitespace-nowrap px-2.5 text-right tabular-nums',
                                                                col.entryCount === 0
                                                                    ? 'text-ink-muted'
                                                                    : 'text-ink',
                                                            )}
                                                        >
                                                            {col.entryCount}{' '}
                                                            {col.entryCount === 1
                                                                ? 'entry'
                                                                : 'entries'}
                                                        </td>
                                                        <td className="whitespace-nowrap px-2.5 text-right font-mono text-xs text-ink-muted tabular-nums">
                                                            {col.updatedLabel}
                                                        </td>
                                                        <td className="whitespace-nowrap pl-2 pr-3">
                                                            <div className="flex items-center justify-end gap-0.5">
                                                                {col.canCreateEntry && (
                                                                    <Link
                                                                        href={col.createUrl}
                                                                        aria-label={`New entry in ${col.title}`}
                                                                        className="inline-flex h-[26px] items-center gap-1 rounded-sm px-2 text-[12.5px] font-medium text-ink-secondary transition-colors hover:bg-border/70 hover:text-ink"
                                                                    >
                                                                        <Plus
                                                                            className="h-3.5 w-3.5"
                                                                            strokeWidth={1.75}
                                                                            aria-hidden="true"
                                                                        />
                                                                        <span>New</span>
                                                                    </Link>
                                                                )}
                                                                {hasAnyStructured &&
                                                                    (col.structured && col.treeUrl ? (
                                                                        <Link
                                                                            href={col.treeUrl}
                                                                            aria-label={`Open ${col.title} tree`}
                                                                            title="Tree"
                                                                            className="inline-flex h-[26px] w-[26px] items-center justify-center rounded-sm text-ink-secondary transition-colors hover:bg-border/70 hover:text-ink"
                                                                        >
                                                                            <ListTree
                                                                                className="h-[15px] w-[15px]"
                                                                                strokeWidth={1.75}
                                                                                aria-hidden="true"
                                                                            />
                                                                        </Link>
                                                                    ) : (
                                                                        <span
                                                                            className="inline-block h-[26px] w-[26px]"
                                                                            aria-hidden="true"
                                                                        />
                                                                    ))}
                                                                {col.canConfigure && (
                                                                    <Link
                                                                        href={col.configureUrl}
                                                                        aria-label={`Configure ${col.title}`}
                                                                        className="inline-flex h-[26px] items-center rounded-sm px-2 text-[12.5px] font-medium text-ink-secondary transition-colors hover:bg-border/70 hover:text-ink"
                                                                    >
                                                                        Configure
                                                                    </Link>
                                                                )}
                                                            </div>
                                                        </td>
                                                    </tr>
                                                );
                                            })}
                                        </tbody>
                                    </table>
                                </div>

                                {/* Mobile Stacked Rows (`<1024px`) */}
                                <div className="divide-y divide-border overflow-hidden rounded-xl border border-border bg-surface shadow-xs lg:hidden">
                                    {filteredCollections.map((col) => {
                                        const Icon = collectionIcon(col);
                                        return (
                                            <div key={col.handle} className="p-3.5">
                                                <div className="flex items-start justify-between gap-3">
                                                    <Link
                                                        href={col.indexUrl}
                                                        className="flex min-w-0 items-center gap-2.5"
                                                    >
                                                        <Icon
                                                            className="h-4 w-4 shrink-0 text-ink-muted"
                                                            strokeWidth={1.75}
                                                            aria-hidden="true"
                                                        />
                                                        <div className="min-w-0">
                                                            <div className="truncate text-sm font-semibold text-ink">
                                                                {col.title}
                                                            </div>
                                                            <div className="truncate font-mono text-[11.5px] text-ink-muted">
                                                                {col.sourcePath}
                                                            </div>
                                                        </div>
                                                    </Link>
                                                    <span
                                                        className={cn(
                                                            'shrink-0 text-xs tabular-nums',
                                                            col.entryCount === 0
                                                                ? 'text-ink-muted'
                                                                : 'font-medium text-ink',
                                                        )}
                                                    >
                                                        {col.entryCount}{' '}
                                                        {col.entryCount === 1
                                                            ? 'entry'
                                                            : 'entries'}
                                                    </span>
                                                </div>

                                                <div className="mt-2.5 flex flex-wrap items-center gap-2 text-xs text-ink-secondary">
                                                    {col.route ? (
                                                        <span className="rounded-sm border border-border bg-subtle px-2 py-0.5 font-mono text-[11px]">
                                                            {col.route}
                                                        </span>
                                                    ) : (
                                                        <span className="text-ink-muted">
                                                            No public route
                                                        </span>
                                                    )}
                                                    {col.structured && (
                                                        <span className="inline-flex items-center gap-1">
                                                            <ListTree className="h-3.5 w-3.5 text-ink-muted" />
                                                            Structured tree
                                                        </span>
                                                    )}
                                                    {col.dated && (
                                                        <span className="inline-flex items-center gap-1">
                                                            <Calendar className="h-3.5 w-3.5 text-ink-muted" />
                                                            Dated
                                                        </span>
                                                    )}
                                                    <span className="ml-auto font-mono text-[11px] text-ink-muted tabular-nums">
                                                        {col.updatedLabel}
                                                    </span>
                                                </div>

                                                <div className="mt-3 flex items-center gap-2 border-t border-border/60 pt-2.5">
                                                    {col.canCreateEntry && (
                                                        <Link
                                                            href={col.createUrl}
                                                            className="inline-flex h-7 items-center gap-1 rounded-sm border border-border bg-surface px-2.5 text-xs font-medium text-ink"
                                                        >
                                                            <Plus className="h-3.5 w-3.5" />
                                                            New
                                                        </Link>
                                                    )}
                                                    {col.structured && col.treeUrl && (
                                                        <Link
                                                            href={col.treeUrl}
                                                            className="inline-flex h-7 items-center gap-1 rounded-sm border border-border bg-surface px-2.5 text-xs font-medium text-ink-secondary"
                                                        >
                                                            <ListTree className="h-3.5 w-3.5" />
                                                            Tree
                                                        </Link>
                                                    )}
                                                    {col.canConfigure && (
                                                        <Link
                                                            href={col.configureUrl}
                                                            className="ml-auto inline-flex h-7 items-center rounded-sm px-2 text-xs font-medium text-ink-secondary hover:text-ink"
                                                        >
                                                            Configure
                                                        </Link>
                                                    )}
                                                </div>
                                            </div>
                                        );
                                    })}
                                </div>
                            </>
                        )}
                    </>
                )}
            </div>

            {/* Create Collection Dialog (`frame:x6y7t4if0l`) */}
            <Dialog open={createOpen} onOpenChange={handleDialogOpenChange}>
                <DialogContent className="max-w-[480px] gap-0 overflow-hidden rounded-[12px] p-0">
                    <DialogHeader className="px-6 pt-5 pb-0">
                        <DialogTitle>Create collection</DialogTitle>
                        <DialogDescription className="sr-only">
                            Create a new flat-file collection, optional route pattern, and starter
                            blueprint.
                        </DialogDescription>
                    </DialogHeader>

                    <form onSubmit={(e) => void handleCreateSubmit(e)} noValidate>
                        <div className="space-y-5 px-6 pt-5 pb-6">
                            {fieldErrors.form && (
                                <div
                                    role="alert"
                                    className="flex items-start gap-2 rounded-md border border-danger-border bg-danger-soft px-3 py-2 text-[13px] text-danger"
                                >
                                    <AlertCircle
                                        className="mt-0.5 h-4 w-4 shrink-0"
                                        strokeWidth={1.75}
                                        aria-hidden="true"
                                    />
                                    <span>{fieldErrors.form}</span>
                                </div>
                            )}

                            <div className="space-y-1.5">
                                <Label htmlFor="collection-title-input">Title</Label>
                                <Input
                                    id="collection-title-input"
                                    name="title"
                                    value={title}
                                    onChange={(e) => handleTitleChange(e.target.value)}
                                    placeholder="Podcasts"
                                    autoFocus
                                    required
                                    aria-invalid={Boolean(fieldErrors.title)}
                                />
                                {fieldErrors.title && (
                                    <div
                                        role="alert"
                                        className="flex items-start gap-1.5 text-[12.5px] text-danger"
                                    >
                                        <AlertCircle
                                            className="mt-0.5 h-3.5 w-3.5 shrink-0"
                                            strokeWidth={1.75}
                                            aria-hidden="true"
                                        />
                                        <span>{fieldErrors.title}</span>
                                    </div>
                                )}
                            </div>

                            <div className="space-y-1.5">
                                <Label htmlFor="collection-handle-input">Handle</Label>
                                <Input
                                    id="collection-handle-input"
                                    name="handle"
                                    value={handle}
                                    onChange={(e) => handleHandleChange(e.target.value)}
                                    onBlur={() => validateFieldOnBlur('handle')}
                                    placeholder="podcasts"
                                    className="font-mono text-[13px]"
                                    required
                                    aria-invalid={Boolean(fieldErrors.handle)}
                                />
                                {fieldErrors.handle ? (
                                    <div
                                        role="alert"
                                        className="flex items-start gap-1.5 text-[12.5px] text-danger"
                                    >
                                        <AlertCircle
                                            className="mt-0.5 h-3.5 w-3.5 shrink-0"
                                            strokeWidth={1.75}
                                            aria-hidden="true"
                                        />
                                        <span>{fieldErrors.handle}</span>
                                    </div>
                                ) : (
                                    <p className="text-[12.5px] leading-[18px] text-ink-secondary">
                                        Generated from the title.
                                    </p>
                                )}
                            </div>

                            <div className="space-y-1.5">
                                <div className="flex items-baseline justify-between">
                                    <Label htmlFor="collection-route-input">Route pattern</Label>
                                    <span className="text-xs text-ink-muted">Optional</span>
                                </div>
                                <Input
                                    id="collection-route-input"
                                    name="route"
                                    value={routePattern}
                                    onChange={(e) => handleRouteChange(e.target.value)}
                                    onBlur={() => validateFieldOnBlur('route')}
                                    placeholder="/podcasts/{slug}"
                                    className="font-mono text-[13px]"
                                    aria-invalid={Boolean(fieldErrors.route)}
                                />
                                {fieldErrors.route ? (
                                    <div
                                        role="alert"
                                        className="flex items-start gap-1.5 text-[12.5px] text-danger"
                                    >
                                        <AlertCircle
                                            className="mt-0.5 h-3.5 w-3.5 shrink-0"
                                            strokeWidth={1.75}
                                            aria-hidden="true"
                                        />
                                        <span>{fieldErrors.route}</span>
                                    </div>
                                ) : (
                                    <p className="text-[12.5px] leading-[18px] text-ink-secondary">
                                        Leave empty if entries have no public page.
                                    </p>
                                )}
                            </div>

                            <div className="divide-y divide-border rounded-md border border-border">
                                <div className="flex items-center gap-4 px-3.5 py-3">
                                    <div className="min-w-0 flex-1">
                                        <label
                                            htmlFor="collection-dated-switch"
                                            className="block text-[13px] font-medium leading-5 text-ink cursor-pointer"
                                        >
                                            Dated entries
                                        </label>
                                        <p className="mt-0.5 text-[12.5px] leading-[18px] text-ink-secondary">
                                            Put the date in each entry&apos;s filename.
                                        </p>
                                    </div>
                                    <Switch
                                        id="collection-dated-switch"
                                        checked={dated}
                                        onCheckedChange={setDated}
                                        aria-label="Dated entries"
                                    />
                                </div>

                                <div className="flex items-center gap-4 px-3.5 py-3">
                                    <div className="min-w-0 flex-1">
                                        <label
                                            htmlFor="collection-structured-switch"
                                            className="block text-[13px] font-medium leading-5 text-ink cursor-pointer"
                                        >
                                            Structured page tree
                                        </label>
                                        <p className="mt-0.5 text-[12.5px] leading-[18px] text-ink-secondary">
                                            Keep entries in an ordered page tree.
                                        </p>
                                    </div>
                                    <Switch
                                        id="collection-structured-switch"
                                        checked={structured}
                                        onCheckedChange={setStructured}
                                        aria-label="Structured page tree"
                                    />
                                </div>
                            </div>
                        </div>

                        <div className="flex items-center justify-end gap-2 border-t border-border bg-canvas px-6 py-3.5">
                            <Button
                                type="button"
                                variant="outline"
                                onClick={() => setCreateOpen(false)}
                                disabled={creating}
                                className="gap-1.5"
                            >
                                <span>Cancel</span>
                                <Kbd>Esc</Kbd>
                            </Button>
                            <Button type="submit" disabled={creating}>
                                {creating ? 'Creating…' : 'Create collection'}
                            </Button>
                        </div>
                    </form>
                </DialogContent>
            </Dialog>
        </StudioLayout>
    );
}
