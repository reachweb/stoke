import * as React from 'react';
import { Head, router, usePage } from '@inertiajs/react';
import {
    Calendar,
    Check,
    ChevronDown,
    Download,
    Info,
    MailOpen,
    Paperclip,
    Search,
    ShieldAlert,
    Trash2,
    X,
} from 'lucide-react';
import { toast } from 'sonner';
import { FormWorkspaceHeader } from '@/components/forms/FormWorkspaceHeader';
import { SubmissionDetailSlideout } from '@/components/forms/SubmissionDetailSlideout';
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
import { StudioLayout } from '@/layouts/StudioLayout';
import { buildJsonHeaders, cpFetch, sanitizeRelativeCpPrefix } from '@/lib/csrf';
import { usePollingFallback } from '@/lib/echo';
import { cn } from '@/lib/utils';
import type {
    EntryScopeOptionDto,
    FormWorkspaceHeaderDto,
    SubmissionColumnDto,
    SubmissionRowDto,
    SubmissionsInboxPayloadDto,
} from '@/types/forms';
import type { SharedPageProps } from '@/types/inertia';

export interface FormSubmissionsProps {
    workspace: FormWorkspaceHeaderDto;
    columns: SubmissionColumnDto[];
    inbox?: SubmissionsInboxPayloadDto;
    filters: {
        tab: 'all' | 'unread' | 'spam' | 'archived' | string;
        q: string;
        entryId: string;
        range: '7d' | '30d' | '90d' | 'all' | string;
    };
    entryOptions: EntryScopeOptionDto[];
    spamRetentionDays: number;
    liveChannel?: string;
}

const RANGE_LABELS: Record<string, string> = {
    '7d': 'Last 7 days',
    '30d': 'Last 30 days',
    '90d': 'Last 90 days',
    all: 'All time',
};

/**
 * Form Submissions Inbox (`T11.8`), implementing Paraframe:
 * - `F9` (`frame:8ya5u8rljb`): live `.live()` inbox table, filter tabs, dynamic columns, floating bulk bar
 * - `F10` (`frame:xilm593lc1`): spam quarantine tab, retention notice, `Empty spam`, Reason pills, `Not spam` rescue
 * - `F11` (`frame:21q8ldvxyh`): 560px detail slideout with `J`/`K` navigation, delivery log, notes
 * - `F12` (`frame:wa79o58ker`): 390×844 mobile layout (Export icon in bar, scrollable tabs, tappable stacked cards)
 */
export default function FormSubmissions({
    workspace,
    columns,
    inbox,
    filters,
    entryOptions,
    spamRetentionDays,
}: FormSubmissionsProps) {
    const page = usePage<SharedPageProps>();
    const cpPrefix = sanitizeRelativeCpPrefix(page.props.brand?.cpPrefix ?? '/cp');
    const reverbEnabled = Boolean(page.props.reverb?.enabled);

    const [searchText, setSearchText] = React.useState(filters.q ?? '');
    const [selectedIds, setSelectedIds] = React.useState<Set<string>>(new Set());
    const [activeSubmissionId, setActiveSubmissionId] = React.useState<string | null>(null);
    const [emptySpamOpen, setEmptySpamOpen] = React.useState(false);
    const [emptyingSpam, setEmptyingSpam] = React.useState(false);

    // Polling fallback when Reverb WebSocket is disabled.
    usePollingFallback(
        () => router.reload({ only: ['inbox', 'workspace', 'nav'] }),
        15_000,
        !reverbEnabled,
    );

    React.useEffect(() => {
        setSelectedIds(new Set());
    }, [filters.tab, filters.q, filters.entryId, filters.range]);

    const items: SubmissionRowDto[] = inbox?.items ?? [];
    const counts = inbox?.counts ?? {
        total: workspace.submissionsCount,
        unread: workspace.unreadCount,
        read: 0,
        replied: 0,
        archived: workspace.archivedCount,
        spam: workspace.spamCount,
    };

    const isSpamTab = filters.tab === 'spam';

    const visitWithFilters = (patch: Partial<FormSubmissionsProps['filters']> & { page?: number }) => {
        const next = {
            tab: patch.tab ?? filters.tab,
            q: patch.q ?? searchText,
            entry_id: patch.entryId !== undefined ? patch.entryId : filters.entryId,
            range: patch.range ?? filters.range,
            page: patch.page ?? 1,
        };
        const params: Record<string, string> = {};
        if (next.tab && next.tab !== 'all') params.tab = next.tab;
        if (next.q.trim()) params.q = next.q.trim();
        if (next.entry_id) params.entry_id = next.entry_id;
        if (next.range && next.range !== '90d') params.range = next.range;
        if (next.page > 1) params.page = String(next.page);

        router.get(`${cpPrefix}/forms/${workspace.handle}/submissions`, params, {
            preserveState: true,
            preserveScroll: true,
            replace: true,
        });
    };

    const exportHref = (format: 'csv' | 'json', onlySelected = false): string => {
        const qs = new URLSearchParams();
        if (filters.tab && filters.tab !== 'all') qs.set('tab', filters.tab);
        if (filters.q) qs.set('q', filters.q);
        if (filters.entryId) qs.set('entry_id', filters.entryId);
        if (filters.range) qs.set('range', filters.range);
        if (onlySelected && selectedIds.size > 0) {
            qs.set('ids', Array.from(selectedIds).join(','));
        }
        const suffix = qs.toString() ? `?${qs.toString()}` : '';
        return `${cpPrefix}/forms/${workspace.handle}/submissions/export.${format}${suffix}`;
    };

    const reloadInbox = () => {
        router.reload({ only: ['inbox', 'workspace', 'nav'] });
    };

    const toggleRowSelection = (id: string) => {
        setSelectedIds((prev) => {
            const next = new Set(prev);
            if (next.has(id)) next.delete(id);
            else next.add(id);
            return next;
        });
    };

    const allSelected = items.length > 0 && items.every((row) => selectedIds.has(row.submissionId));
    const someSelected = selectedIds.size > 0;

    const toggleAll = () => {
        if (allSelected) {
            setSelectedIds(new Set());
        } else {
            setSelectedIds(new Set(items.map((r) => r.submissionId)));
        }
    };

    const runBulkAction = async (action: string) => {
        if (selectedIds.size === 0) return;
        try {
            const resp = await cpFetch(`${cpPrefix}/forms/${workspace.handle}/submissions/bulk`, {
                method: 'POST',
                headers: buildJsonHeaders(),
                body: JSON.stringify({ action, ids: Array.from(selectedIds) }),
            });
            const data = (await resp.json().catch(() => ({}))) as {
                affected?: number;
                message?: string;
            };
            if (!resp.ok) {
                toast.error(data.message ?? 'Bulk action failed.');
                return;
            }
            toast.success(`Updated ${data.affected ?? selectedIds.size} submission(s).`);
            setSelectedIds(new Set());
            reloadInbox();
        } catch {
            toast.error('Network error while running bulk action.');
        }
    };

    const handleRescueRow = async (submissionId: string) => {
        try {
            const resp = await cpFetch(
                `${cpPrefix}/forms/${workspace.handle}/submissions/${submissionId}/rescue`,
                {
                    method: 'POST',
                    headers: buildJsonHeaders(),
                    body: JSON.stringify({ dispatchNotifications: true }),
                },
            );
            const data = (await resp.json().catch(() => ({}))) as {
                dispatchedDeliveries?: number;
                message?: string;
            };
            if (!resp.ok) {
                toast.error(data.message ?? 'Could not rescue submission.');
                return;
            }
            toast.success(
                data.dispatchedDeliveries
                    ? `Moved to inbox and queued ${data.dispatchedDeliveries} notification(s).`
                    : 'Moved out of spam.',
            );
            reloadInbox();
        } catch {
            toast.error('Network error while rescuing submission.');
        }
    };

    const handleDeleteRow = async (submissionId: string) => {
        try {
            const resp = await cpFetch(
                `${cpPrefix}/forms/${workspace.handle}/submissions/${submissionId}`,
                { method: 'DELETE', headers: buildJsonHeaders() },
            );
            if (!resp.ok) {
                toast.error('Could not delete submission.');
                return;
            }
            toast.success('Submission deleted.');
            reloadInbox();
        } catch {
            toast.error('Network error while deleting submission.');
        }
    };

    const handleEmptySpam = async () => {
        setEmptyingSpam(true);
        try {
            const resp = await cpFetch(
                `${cpPrefix}/forms/${workspace.handle}/submissions/spam`,
                { method: 'DELETE', headers: buildJsonHeaders() },
            );
            const data = (await resp.json().catch(() => ({}))) as { deleted?: number };
            if (!resp.ok) {
                toast.error('Could not empty spam.');
                return;
            }
            toast.success(`Deleted ${data.deleted ?? 0} spam submission(s).`);
            setEmptySpamOpen(false);
            reloadInbox();
        } catch {
            toast.error('Network error while emptying spam.');
        } finally {
            setEmptyingSpam(false);
        }
    };

    const filterTabs = [
        { key: 'all', label: 'All', count: counts.total },
        { key: 'unread', label: 'Unread', count: counts.unread },
        { key: 'spam', label: 'Spam', count: counts.spam },
        { key: 'archived', label: 'Archived', count: counts.archived },
    ] as const;

    const primaryCol = columns[0];
    const secondCol = columns[1];
    const chipCol = columns.find((c) => c.displayKind === 'chip') ?? columns[2];
    const msgCol = columns.find((c) => c.displayKind === 'truncate') ?? columns[3];

    const mobileExportBtn = workspace.canExportSubmissions ? (
        <DropdownMenu>
            <DropdownMenuTrigger asChild>
                <button
                    type="button"
                    aria-label="Export submissions"
                    className="grid h-8 w-8 place-items-center rounded-md text-ink-secondary hover:bg-interactive-hover hover:text-ink"
                >
                    <Download className="h-4 w-4" strokeWidth={1.75} />
                </button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end">
                <DropdownMenuItem asChild>
                    <a href={exportHref('csv')}>Export CSV</a>
                </DropdownMenuItem>
                <DropdownMenuItem asChild>
                    <a href={exportHref('json')}>Export JSON</a>
                </DropdownMenuItem>
            </DropdownMenuContent>
        </DropdownMenu>
    ) : null;

    return (
        <StudioLayout
            activeSection="forms"
            customTopBar={(helpers) => (
                <FormWorkspaceHeader
                    workspace={workspace}
                    activeTab="submissions"
                    helpers={helpers}
                    mobileRightAction={mobileExportBtn}
                />
            )}
        >
            <Head title={`${workspace.title} · Submissions`} />

            <div className="mx-auto w-full max-w-[1200px] px-3 py-4 sm:px-8 sm:py-5">
                {/* Filter Tabs (`F9`, `F10`, scrollable on `F12` mobile) */}
                <div
                    role="tablist"
                    aria-label="Submission status filter"
                    className="flex items-center gap-5 overflow-x-auto border-b border-border"
                >
                    {filterTabs.map((tab) => {
                        const active = filters.tab === tab.key;
                        return (
                            <button
                                key={tab.key}
                                type="button"
                                role="tab"
                                aria-selected={active}
                                onClick={() => visitWithFilters({ tab: tab.key })}
                                className={cn(
                                    'relative inline-flex shrink-0 items-center gap-1.5 pb-2.5 text-[13.5px] font-medium transition-colors',
                                    active
                                        ? 'text-ink'
                                        : 'text-ink-muted hover:text-ink-secondary',
                                )}
                            >
                                <span>{tab.label}</span>
                                <span
                                    className={cn(
                                        'rounded-sm px-1.5 py-0.5 text-[11.5px] tabular-nums',
                                        active
                                            ? 'bg-subtle text-ink'
                                            : 'text-ink-muted',
                                    )}
                                >
                                    {tab.count}
                                </span>
                                {active && (
                                    <span
                                        className="pointer-events-none absolute right-0 bottom-0 left-0 h-[2px] bg-signal"
                                        aria-hidden="true"
                                    />
                                )}
                            </button>
                        );
                    })}
                </div>

                {/* Desktop Filter Toolbar (`F9` & `F10`) */}
                <div className="mt-4 hidden flex-wrap items-center justify-between gap-2.5 md:flex">
                    <div className="flex flex-wrap items-center gap-2">
                        <form
                            onSubmit={(e) => {
                                e.preventDefault();
                                visitWithFilters({ q: searchText });
                            }}
                            className="relative w-[240px]"
                        >
                            <Search
                                className="pointer-events-none absolute top-1/2 left-2.5 h-3.5 w-3.5 -translate-y-1/2 text-ink-muted"
                                aria-hidden="true"
                            />
                            <Input
                                value={searchText}
                                onChange={(e) => setSearchText(e.target.value)}
                                placeholder="Search submissions..."
                                className="h-8 pl-8 text-[12.5px]"
                            />
                        </form>

                        {entryOptions.length > 0 && (
                            <select
                                aria-label="Filter by entry"
                                value={filters.entryId}
                                onChange={(e) => visitWithFilters({ entryId: e.target.value })}
                                className="h-8 rounded-md border border-border bg-surface px-2.5 text-[12.5px] text-ink"
                            >
                                <option value="">All entries</option>
                                {entryOptions.map((opt) => (
                                    <option key={opt.id} value={opt.id}>
                                        {opt.title}
                                    </option>
                                ))}
                            </select>
                        )}

                        <DropdownMenu>
                            <DropdownMenuTrigger asChild>
                                <Button
                                    type="button"
                                    variant="outline"
                                    size="sm"
                                    className="h-8 gap-1.5 text-[12.5px] font-normal text-ink-secondary"
                                >
                                    <Calendar className="h-3.5 w-3.5 text-ink-muted" />
                                    <span>{RANGE_LABELS[filters.range] ?? 'Last 90 days'}</span>
                                    <ChevronDown className="h-3.5 w-3.5 text-ink-muted" />
                                </Button>
                            </DropdownMenuTrigger>
                            <DropdownMenuContent align="start">
                                {Object.entries(RANGE_LABELS).map(([k, label]) => (
                                    <DropdownMenuItem
                                        key={k}
                                        onSelect={() => visitWithFilters({ range: k })}
                                    >
                                        {label}
                                    </DropdownMenuItem>
                                ))}
                            </DropdownMenuContent>
                        </DropdownMenu>
                    </div>

                    {workspace.canExportSubmissions && (
                        <DropdownMenu>
                            <DropdownMenuTrigger asChild>
                                <Button
                                    type="button"
                                    variant="outline"
                                    size="sm"
                                    className="h-8 gap-1.5 text-[12.5px]"
                                >
                                    <Download className="h-3.5 w-3.5" />
                                    <span>Export</span>
                                    <ChevronDown className="h-3.5 w-3.5 text-ink-muted" />
                                </Button>
                            </DropdownMenuTrigger>
                            <DropdownMenuContent align="end">
                                <DropdownMenuItem asChild>
                                    <a href={exportHref('csv')}>Export as CSV</a>
                                </DropdownMenuItem>
                                <DropdownMenuItem asChild>
                                    <a href={exportHref('json')}>Export as JSON</a>
                                </DropdownMenuItem>
                            </DropdownMenuContent>
                        </DropdownMenu>
                    )}
                </div>

                {/* Spam Quarantine Notice Banner (`F10`) */}
                {isSpamTab && (
                    <div className="mt-3.5 flex flex-wrap items-center justify-between gap-3 rounded-lg border border-border bg-subtle/80 px-3.5 py-2.5 text-[12.5px] text-ink-secondary">
                        <div className="flex items-center gap-2">
                            <Info className="h-4 w-4 shrink-0 text-ink-muted" aria-hidden="true" />
                            <span>
                                Flagged submissions don&apos;t trigger emails or webhooks and
                                auto-delete after {spamRetentionDays} days.
                            </span>
                        </div>
                        {workspace.canDeleteSubmissions && counts.spam > 0 && (
                            <button
                                type="button"
                                onClick={() => setEmptySpamOpen(true)}
                                className="text-[12.5px] font-medium text-danger hover:underline"
                            >
                                Empty spam
                            </button>
                        )}
                    </div>
                )}

                {/* Desktop Compact 36px-row Table (`F9` & `F10`) */}
                <div className="mt-3.5 hidden overflow-hidden rounded-xl border border-border bg-surface md:block">
                    <div className="overflow-x-auto">
                        <table className="w-full border-collapse text-left text-[13px]">
                            <thead>
                                <tr className="border-b border-border bg-subtle/60 text-[11px] font-medium uppercase tracking-[0.5px] text-ink-muted">
                                    <th className="w-10 py-2.5 pl-3.5 pr-1">
                                        <button
                                            type="button"
                                            role="checkbox"
                                            aria-checked={
                                                allSelected
                                                    ? true
                                                    : someSelected
                                                      ? 'mixed'
                                                      : false
                                            }
                                            aria-label="Select all submissions"
                                            onClick={toggleAll}
                                            className={cn(
                                                'grid h-4 w-4 place-items-center rounded-[4px] border transition-colors',
                                                allSelected || someSelected
                                                    ? 'border-signal bg-signal text-ink'
                                                    : 'border-border-strong bg-surface',
                                            )}
                                        >
                                            {allSelected ? (
                                                <Check className="h-3 w-3 stroke-[2.5]" />
                                            ) : someSelected ? (
                                                <span className="h-0.5 w-2 bg-current" />
                                            ) : null}
                                        </button>
                                    </th>
                                    {!isSpamTab && <th className="w-4 px-0 py-2.5" />}
                                    {columns.map((col) => (
                                        <th key={col.handle} className="px-3 py-2.5 font-medium">
                                            {col.label}
                                        </th>
                                    ))}
                                    {isSpamTab ? (
                                        <th className="px-3 py-2.5 font-medium">Reason</th>
                                    ) : (
                                        <th className="px-3 py-2.5 font-medium">Files</th>
                                    )}
                                    <th className="px-3 py-2.5 text-right font-medium">
                                        Submitted ↓
                                    </th>
                                    {isSpamTab && <th className="py-2.5 pr-3.5 pl-2" />}
                                </tr>
                            </thead>
                            <tbody className="divide-y divide-border">
                                {!inbox ? (
                                    <tr>
                                        <td
                                            colSpan={columns.length + 4}
                                            className="px-4 py-10 text-center text-[13px] text-ink-muted"
                                        >
                                            Loading submissions…
                                        </td>
                                    </tr>
                                ) : items.length === 0 ? (
                                    <tr>
                                        <td
                                            colSpan={columns.length + 4}
                                            className="px-4 py-12 text-center text-[13px] text-ink-muted"
                                        >
                                            {isSpamTab
                                                ? 'No quarantined spam submissions.'
                                                : 'No submissions yet.'}
                                        </td>
                                    </tr>
                                ) : (
                                    items.map((row) => {
                                        const selected = selectedIds.has(row.submissionId);
                                        return (
                                            <tr
                                                key={row.submissionId}
                                                onClick={() =>
                                                    setActiveSubmissionId(row.submissionId)
                                                }
                                                className={cn(
                                                    'relative h-9 cursor-pointer transition-colors',
                                                    selected
                                                        ? 'bg-accent-soft/70'
                                                        : 'hover:bg-interactive-hover/60',
                                                )}
                                            >
                                                <td
                                                    className={cn(
                                                        'relative py-2 pl-3.5 pr-1',
                                                        selected &&
                                                            'before:absolute before:inset-y-0 before:left-0 before:w-[3px] before:bg-signal',
                                                    )}
                                                    onClick={(e) => e.stopPropagation()}
                                                >
                                                    <button
                                                        type="button"
                                                        role="checkbox"
                                                        aria-checked={selected}
                                                        aria-label={`Select submission ${row.submissionId}`}
                                                        onClick={() =>
                                                            toggleRowSelection(row.submissionId)
                                                        }
                                                        className={cn(
                                                            'grid h-4 w-4 place-items-center rounded-[4px] border transition-colors',
                                                            selected
                                                                ? 'border-signal bg-signal text-ink'
                                                                : 'border-border-strong bg-surface',
                                                        )}
                                                    >
                                                        {selected && (
                                                            <Check className="h-3 w-3 stroke-[2.5]" />
                                                        )}
                                                    </button>
                                                </td>

                                                {!isSpamTab && (
                                                    <td className="px-0 py-2">
                                                        {row.isUnread && (
                                                            <span
                                                                className="inline-block h-1.5 w-1.5 rounded-full bg-signal"
                                                                aria-label="Unread"
                                                            />
                                                        )}
                                                    </td>
                                                )}

                                                {columns.map((col) => {
                                                    const val = row.cells[col.handle] ?? '';
                                                    if (col.displayKind === 'primary') {
                                                        return (
                                                            <td
                                                                key={col.handle}
                                                                className={cn(
                                                                    'max-w-[180px] truncate px-3 py-2',
                                                                    !isSpamTab && row.isUnread
                                                                        ? 'font-medium text-ink'
                                                                        : 'text-ink-secondary',
                                                                )}
                                                            >
                                                                {val || '—'}
                                                            </td>
                                                        );
                                                    }
                                                    if (col.displayKind === 'mono') {
                                                        return (
                                                            <td
                                                                key={col.handle}
                                                                className="max-w-[200px] truncate px-3 py-2 font-mono text-[12px] text-ink-secondary"
                                                            >
                                                                {val || '—'}
                                                            </td>
                                                        );
                                                    }
                                                    if (col.displayKind === 'chip') {
                                                        return (
                                                            <td key={col.handle} className="px-3 py-2">
                                                                {val ? (
                                                                    <span className="inline-flex rounded bg-subtle px-2 py-0.5 text-[11.5px] font-medium text-ink-secondary">
                                                                        {val}
                                                                    </span>
                                                                ) : (
                                                                    <span className="text-ink-muted">
                                                                        —
                                                                    </span>
                                                                )}
                                                            </td>
                                                        );
                                                    }
                                                    return (
                                                        <td
                                                            key={col.handle}
                                                            className={cn(
                                                                'max-w-[320px] truncate px-3 py-2',
                                                                !isSpamTab && row.isUnread
                                                                    ? 'text-ink'
                                                                    : 'text-ink-secondary',
                                                            )}
                                                        >
                                                            {val || '—'}
                                                        </td>
                                                    );
                                                })}

                                                {isSpamTab ? (
                                                    <td className="px-3 py-2">
                                                        {row.spamReasonLabels.length > 0 ? (
                                                            <span className="inline-flex rounded bg-subtle px-2 py-0.5 text-[11.5px] font-medium text-ink-secondary">
                                                                {row.spamReasonLabels[0]}
                                                            </span>
                                                        ) : (
                                                            <span className="text-ink-muted">
                                                                Spam
                                                            </span>
                                                        )}
                                                    </td>
                                                ) : (
                                                    <td className="px-3 py-2 font-mono text-[12px] text-ink-muted">
                                                        {row.fileCount > 0 ? (
                                                            <span className="inline-flex items-center gap-1">
                                                                <Paperclip className="h-3 w-3" />
                                                                {row.fileCount}
                                                            </span>
                                                        ) : null}
                                                    </td>
                                                )}

                                                <td className="whitespace-nowrap px-3 py-2 text-right font-mono text-[12px] text-ink-muted">
                                                    {row.createdTable}
                                                </td>

                                                {isSpamTab && (
                                                    <td
                                                        className="whitespace-nowrap py-1.5 pr-3.5 pl-2 text-right"
                                                        onClick={(e) => e.stopPropagation()}
                                                    >
                                                        <div className="inline-flex items-center gap-1.5">
                                                            {workspace.canManageSubmissions && (
                                                                <Button
                                                                    type="button"
                                                                    variant="outline"
                                                                    size="sm"
                                                                    className="h-7 px-2.5 text-xs"
                                                                    onClick={() =>
                                                                        void handleRescueRow(
                                                                            row.submissionId,
                                                                        )
                                                                    }
                                                                >
                                                                    Not spam
                                                                </Button>
                                                            )}
                                                            {workspace.canDeleteSubmissions && (
                                                                <button
                                                                    type="button"
                                                                    aria-label="Delete spam submission"
                                                                    onClick={() =>
                                                                        void handleDeleteRow(
                                                                            row.submissionId,
                                                                        )
                                                                    }
                                                                    className="grid h-7 w-7 place-items-center rounded text-danger hover:bg-danger-soft"
                                                                >
                                                                    <Trash2 className="h-3.5 w-3.5" />
                                                                </button>
                                                            )}
                                                        </div>
                                                    </td>
                                                )}
                                            </tr>
                                        );
                                    })
                                )}
                            </tbody>
                        </table>
                    </div>

                    {inbox && inbox.total > 0 && (
                        <div className="flex items-center justify-between border-t border-border px-4 py-2.5 text-[12px] text-ink-muted">
                            <span>
                                Showing {(inbox.page - 1) * inbox.perPage + 1}–
                                {Math.min(inbox.page * inbox.perPage, inbox.total)} of{' '}
                                {inbox.total}
                            </span>
                            <div className="flex items-center gap-2">
                                <span>
                                    Page {inbox.page} of {inbox.totalPages}
                                </span>
                                {inbox.page > 1 && (
                                    <Button
                                        type="button"
                                        variant="outline"
                                        size="sm"
                                        className="h-7 px-2 text-xs"
                                        onClick={() => visitWithFilters({ page: inbox.page - 1 })}
                                    >
                                        Prev
                                    </Button>
                                )}
                                {inbox.page < inbox.totalPages && (
                                    <Button
                                        type="button"
                                        variant="outline"
                                        size="sm"
                                        className="h-7 px-2 text-xs"
                                        onClick={() => visitWithFilters({ page: inbox.page + 1 })}
                                    >
                                        Next
                                    </Button>
                                )}
                            </div>
                        </div>
                    )}
                </div>

                {/* Mobile Stacked Cards (`F12`: `frame:wa79o58ker`) */}
                <div className="mt-3.5 space-y-2.5 md:hidden">
                    {items.length === 0 ? (
                        <div className="rounded-xl border border-border bg-surface p-8 text-center text-[13px] text-ink-muted">
                            {isSpamTab ? 'No quarantined spam.' : 'No submissions yet.'}
                        </div>
                    ) : (
                        items.map((row) => {
                            const primaryVal = primaryCol ? row.cells[primaryCol.handle] : row.submissionId;
                            const emailVal = secondCol ? row.cells[secondCol.handle] : '';
                            const chipVal = chipCol ? row.cells[chipCol.handle] : '';
                            const msgVal = msgCol ? row.cells[msgCol.handle] : '';
                            return (
                                <button
                                    key={row.submissionId}
                                    type="button"
                                    onClick={() => setActiveSubmissionId(row.submissionId)}
                                    className="block w-full rounded-xl border border-border bg-surface p-3 text-left transition-colors active:bg-subtle"
                                >
                                    <div className="flex items-start justify-between gap-2">
                                        <div className="flex min-w-0 items-center gap-1.5">
                                            <span
                                                className={cn(
                                                    'truncate text-[14px]',
                                                    row.isUnread && !isSpamTab
                                                        ? 'font-semibold text-ink'
                                                        : 'font-medium text-ink-secondary',
                                                )}
                                            >
                                                {primaryVal || row.submissionId}
                                            </span>
                                            {row.isUnread && !isSpamTab && (
                                                <span
                                                    className="h-1.5 w-1.5 shrink-0 rounded-full bg-signal"
                                                    aria-label="Unread"
                                                />
                                            )}
                                        </div>
                                        <span className="shrink-0 font-mono text-[11.5px] text-ink-muted">
                                            {row.createdTable}
                                        </span>
                                    </div>
                                    {emailVal && (
                                        <div className="mt-0.5 truncate font-mono text-[12px] text-ink-muted">
                                            {emailVal}
                                        </div>
                                    )}
                                    {msgVal && (
                                        <p className="mt-1.5 line-clamp-2 text-[13px] leading-snug text-ink-secondary">
                                            {msgVal}
                                        </p>
                                    )}
                                    <div className="mt-2 flex flex-wrap items-center gap-2">
                                        {chipVal && (
                                            <span className="rounded bg-subtle px-2 py-0.5 text-[11.5px] font-medium text-ink-secondary">
                                                {chipVal}
                                            </span>
                                        )}
                                        {row.fileCount > 0 && (
                                            <span className="inline-flex items-center gap-1 font-mono text-[11.5px] text-ink-muted">
                                                <Paperclip className="h-3 w-3" />
                                                {row.fileCount}
                                            </span>
                                        )}
                                    </div>
                                </button>
                            );
                        })
                    )}
                </div>
            </div>

            {/* Floating Bulk Action Bar (`F9`) */}
            {someSelected && (
                <div className="fixed bottom-5 left-1/2 z-40 flex -translate-x-1/2 items-center gap-1 rounded-xl bg-ink px-3 py-2 text-[12.5px] text-canvas shadow-xl">
                    <button
                        type="button"
                        onClick={() => setSelectedIds(new Set())}
                        aria-label="Clear selection"
                        className="inline-flex items-center gap-1.5 rounded px-2 py-1 hover:bg-white/10"
                    >
                        <X className="h-3.5 w-3.5" />
                        <span className="font-medium tabular-nums">
                            {selectedIds.size} selected
                        </span>
                    </button>
                    <span className="mx-1 h-4 w-px bg-white/15" aria-hidden="true" />
                    {workspace.canManageSubmissions && (
                        <>
                            <button
                                type="button"
                                onClick={() => void runBulkAction('mark_read')}
                                className="inline-flex items-center gap-1.5 rounded px-2.5 py-1 hover:bg-white/10"
                            >
                                <MailOpen className="h-3.5 w-3.5" />
                                <span>Mark read</span>
                            </button>
                            <button
                                type="button"
                                onClick={() => void runBulkAction('mark_spam')}
                                className="inline-flex items-center gap-1.5 rounded px-2.5 py-1 hover:bg-white/10"
                            >
                                <ShieldAlert className="h-3.5 w-3.5" />
                                <span>Mark spam</span>
                            </button>
                        </>
                    )}
                    {workspace.canExportSubmissions && (
                        <a
                            href={exportHref('csv', true)}
                            className="inline-flex items-center gap-1.5 rounded px-2.5 py-1 hover:bg-white/10"
                        >
                            <Download className="h-3.5 w-3.5" />
                            <span>Export selected</span>
                        </a>
                    )}
                    {workspace.canDeleteSubmissions && (
                        <>
                            <span className="mx-1 h-4 w-px bg-white/15" aria-hidden="true" />
                            <button
                                type="button"
                                onClick={() => void runBulkAction('delete')}
                                className="inline-flex items-center gap-1.5 rounded px-2.5 py-1 text-red-400 hover:bg-red-500/15"
                            >
                                <Trash2 className="h-3.5 w-3.5" />
                                <span>Delete</span>
                            </button>
                        </>
                    )}
                </div>
            )}

            <SubmissionDetailSlideout
                open={Boolean(activeSubmissionId)}
                cpPrefix={cpPrefix}
                formHandle={workspace.handle}
                submissionId={activeSubmissionId}
                canManage={workspace.canManageSubmissions}
                canDelete={workspace.canDeleteSubmissions}
                onClose={() => setActiveSubmissionId(null)}
                onNavigate={(id) => setActiveSubmissionId(id)}
                onMutated={reloadInbox}
            />

            <AlertDialog open={emptySpamOpen} onOpenChange={setEmptySpamOpen}>
                <AlertDialogContent>
                    <AlertDialogHeader>
                        <AlertDialogTitle>Empty spam?</AlertDialogTitle>
                        <AlertDialogDescription>
                            This permanently deletes all {counts.spam} quarantined spam submissions
                            and any uploaded files for {workspace.title}.
                        </AlertDialogDescription>
                    </AlertDialogHeader>
                    <AlertDialogFooter>
                        <AlertDialogCancel disabled={emptyingSpam}>Cancel</AlertDialogCancel>
                        <AlertDialogAction
                            disabled={emptyingSpam}
                            onClick={(e) => {
                                e.preventDefault();
                                void handleEmptySpam();
                            }}
                            className="bg-danger text-white hover:bg-danger/90"
                        >
                            {emptyingSpam ? 'Emptying…' : 'Empty spam'}
                        </AlertDialogAction>
                    </AlertDialogFooter>
                </AlertDialogContent>
            </AlertDialog>
        </StudioLayout>
    );
}
