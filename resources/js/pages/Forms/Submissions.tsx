import * as React from 'react';
import { Head, router, usePage } from '@inertiajs/react';
import { Calendar, ChevronDown, Download, Info, Search } from 'lucide-react';
import { toast } from 'sonner';
import { FormWorkspaceHeader } from '@/components/forms/FormWorkspaceHeader';
import { SubmissionDetailSlideout } from '@/components/forms/SubmissionDetailSlideout';
import { SubmissionsBulkBar } from '@/components/forms/submissions/SubmissionsBulkBar';
import { SubmissionsMobileList } from '@/components/forms/submissions/SubmissionsMobileList';
import { SubmissionsTable } from '@/components/forms/submissions/SubmissionsTable';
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
}

const RANGE_LABELS: Record<string, string> = {
    '7d': 'Last 7 days',
    '30d': 'Last 30 days',
    '90d': 'Last 90 days',
    all: 'All time',
};

/**
 * Form Submissions Inbox (`T11.8`), implementing Paraframe `F9`–`F12`.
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

    const [searchText, setSearchText] = React.useState(filters.q ?? '');
    const [selectedIds, setSelectedIds] = React.useState<Set<string>>(new Set());
    const [activeSubmissionId, setActiveSubmissionId] = React.useState<string | null>(null);
    const [emptySpamOpen, setEmptySpamOpen] = React.useState(false);
    const [emptyingSpam, setEmptyingSpam] = React.useState(false);
    const [bulkDeleteOpen, setBulkDeleteOpen] = React.useState(false);
    const [bulkBusy, setBulkBusy] = React.useState(false);

    // Automatic polling fallback whenever Reverb is disabled or temporarily disconnected.
    usePollingFallback(
        () => router.reload({ only: ['inbox', 'workspace', 'nav'] }),
        15_000,
    );

    React.useEffect(() => {
        setSelectedIds(new Set());
    }, [filters.tab, filters.q, filters.entryId, filters.range, inbox?.page]);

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

    const visitWithFilters = (
        patch: Partial<FormSubmissionsProps['filters']> & { page?: number },
    ) => {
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

    const allSelected =
        items.length > 0 && items.every((row) => selectedIds.has(row.submissionId));
    const someSelected = selectedIds.size > 0;

    const toggleAll = () => {
        if (allSelected) {
            setSelectedIds(new Set());
        } else {
            setSelectedIds(new Set(items.map((r) => r.submissionId)));
        }
    };

    const runBulkAction = async (action: string) => {
        if (selectedIds.size === 0 || bulkBusy) return;
        setBulkBusy(true);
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
            const verb = action === 'delete' ? 'Deleted' : 'Updated';
            toast.success(`${verb} ${data.affected ?? selectedIds.size} submission(s).`);
            setSelectedIds(new Set());
            if (action === 'delete') setBulkDeleteOpen(false);
            reloadInbox();
        } catch {
            toast.error('Network error while running bulk action.');
        } finally {
            setBulkBusy(false);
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
        if (emptyingSpam) return;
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
                                        active ? 'bg-subtle text-ink' : 'text-ink-muted',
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

                <SubmissionsTable
                    workspace={workspace}
                    columns={columns}
                    inbox={inbox}
                    items={items}
                    isSpamTab={isSpamTab}
                    selectedIds={selectedIds}
                    allSelected={allSelected}
                    someSelected={someSelected}
                    onToggleAll={toggleAll}
                    onToggleRow={toggleRowSelection}
                    onOpenDetail={setActiveSubmissionId}
                    onRescueRow={(id) => void handleRescueRow(id)}
                    onDeleteRow={(id) => void handleDeleteRow(id)}
                    onPageChange={(nextPage) => visitWithFilters({ page: nextPage })}
                />

                <SubmissionsMobileList
                    columns={columns}
                    items={items}
                    isSpamTab={isSpamTab}
                    onOpenDetail={setActiveSubmissionId}
                />
            </div>

            <SubmissionsBulkBar
                selectedCount={selectedIds.size}
                canManageSubmissions={workspace.canManageSubmissions}
                canExportSubmissions={workspace.canExportSubmissions}
                canDeleteSubmissions={workspace.canDeleteSubmissions}
                busy={bulkBusy}
                exportSelectedHref={exportHref('csv', true)}
                onClear={() => setSelectedIds(new Set())}
                onMarkRead={() => void runBulkAction('mark_read')}
                onMarkSpam={() => void runBulkAction('mark_spam')}
                onRequestDelete={() => setBulkDeleteOpen(true)}
            />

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

            <AlertDialog
                open={bulkDeleteOpen}
                onOpenChange={(next) => {
                    if (!bulkBusy) setBulkDeleteOpen(next);
                }}
            >
                <AlertDialogContent>
                    <AlertDialogHeader>
                        <AlertDialogTitle>
                            Delete {selectedIds.size} selected submission
                            {selectedIds.size === 1 ? '' : 's'}?
                        </AlertDialogTitle>
                        <AlertDialogDescription>
                            This permanently deletes the selected submissions and any uploaded files
                            for {workspace.title}. This action cannot be undone.
                        </AlertDialogDescription>
                    </AlertDialogHeader>
                    <AlertDialogFooter>
                        <AlertDialogCancel disabled={bulkBusy}>Cancel</AlertDialogCancel>
                        <AlertDialogAction
                            disabled={bulkBusy}
                            onClick={(e) => {
                                e.preventDefault();
                                void runBulkAction('delete');
                            }}
                            className="bg-danger text-white hover:bg-danger/90"
                        >
                            {bulkBusy ? 'Deleting…' : 'Delete selected'}
                        </AlertDialogAction>
                    </AlertDialogFooter>
                </AlertDialogContent>
            </AlertDialog>

            <AlertDialog
                open={emptySpamOpen}
                onOpenChange={(next) => {
                    if (!emptyingSpam) setEmptySpamOpen(next);
                }}
            >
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
