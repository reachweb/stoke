import * as React from 'react';
import { Head, Link, router, usePage } from '@inertiajs/react';
import {
    Copy,
    FileText,
    Inbox,
    Link2,
    MoreHorizontal,
    Pencil,
    Plus,
    Search,
    Trash2,
} from 'lucide-react';
import { toast } from 'sonner';
import { CreateFormDialog } from '@/components/forms/CreateFormDialog';
import { FormStatusBadge } from '@/components/forms/FormWorkspaceHeader';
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
    DropdownMenuSeparator,
    DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import { Input } from '@/components/ui/input';
import { StudioLayout } from '@/layouts/StudioLayout';
import { buildJsonHeaders, cpFetch, sanitizeRelativeCpPrefix } from '@/lib/csrf';
import { cn } from '@/lib/utils';
import type { FormIndexRowDto, FormStatusCountsDto } from '@/types/forms';
import type { SharedPageProps } from '@/types/inertia';

export interface FormsIndexProps {
    forms: FormIndexRowDto[];
    statusCounts: FormStatusCountsDto;
    canCreate: boolean;
}

type StatusFilter = 'all' | 'open' | 'scheduled' | 'closed';

/**
 * Forms Index page (`T11.6`), implementing Paraframe `F1` (`frame:3nb3dcqy58`) and
 * `F2` (`frame:zkb2ep8y93` empty state):
 * - Empty state: quiet bordered empty panel with `Inbox` tile, "No forms yet", description, and "+ New form"
 * - Populated state: status filter tabs, search field, compact 36px-row table with mono `/f/{handle}`
 *   or `Entry-scoped` address column, status icon + label, tabular submission counts / caps,
 *   coral unread dot, relative last submission, `Submissions` link and `⋯` menu.
 */
export default function FormsIndex({ forms, statusCounts, canCreate }: FormsIndexProps) {
    const page = usePage<SharedPageProps>();
    const cpPrefix = sanitizeRelativeCpPrefix(page.props.brand?.cpPrefix ?? '/cp');

    const [search, setSearch] = React.useState('');
    const [statusFilter, setStatusFilter] = React.useState<StatusFilter>('all');
    const [createOpen, setCreateOpen] = React.useState(false);
    const [deleteTarget, setDeleteTarget] = React.useState<FormIndexRowDto | null>(null);
    const [deleting, setDeleting] = React.useState(false);

    const filteredForms = React.useMemo(() => {
        const needle = search.trim().toLowerCase();
        return forms.filter((f) => {
            if (statusFilter === 'open' && f.runtimeStatus !== 'open') return false;
            if (statusFilter === 'scheduled' && f.runtimeStatus !== 'scheduled') return false;
            if (
                statusFilter === 'closed' &&
                f.runtimeStatus !== 'closed' &&
                f.runtimeStatus !== 'limit_reached'
            ) {
                return false;
            }
            if (
                needle &&
                !f.title.toLowerCase().includes(needle) &&
                !f.handle.toLowerCase().includes(needle) &&
                !(f.publicPath ?? '').toLowerCase().includes(needle)
            ) {
                return false;
            }
            return true;
        });
    }, [forms, search, statusFilter]);

    const handleCopyUrl = async (form: FormIndexRowDto) => {
        const url = form.publicUrl ?? (form.publicPath ? `${window.location.origin}${form.publicPath}` : null);
        if (!url) return;
        try {
            await navigator.clipboard.writeText(url);
            toast.success(`Copied ${url}`);
        } catch {
            toast.error('Could not copy URL to clipboard.');
        }
    };

    const handleDuplicate = async (form: FormIndexRowDto) => {
        try {
            const resp = await cpFetch(`${cpPrefix}/forms/${form.handle}/duplicate`, {
                method: 'POST',
                headers: buildJsonHeaders(),
            });
            const data = (await resp.json().catch(() => ({}))) as {
                ok?: boolean;
                title?: string;
                message?: string;
            };
            if (!resp.ok) {
                toast.error(data.message ?? 'Could not duplicate form.');
                return;
            }
            toast.success(`Duplicated as "${data.title ?? `${form.title} (Copy)`}".`);
            router.reload({ only: ['forms', 'statusCounts', 'nav'] });
        } catch {
            toast.error('Network error while duplicating form.');
        }
    };

    const handleConfirmDelete = async () => {
        if (!deleteTarget) return;
        setDeleting(true);
        try {
            const resp = await cpFetch(`${cpPrefix}/forms/${deleteTarget.handle}`, {
                method: 'DELETE',
                headers: buildJsonHeaders(),
            });
            const data = (await resp.json().catch(() => ({}))) as { message?: string };
            if (!resp.ok) {
                toast.error(data.message ?? 'Could not delete form.');
                return;
            }
            toast.success(`Deleted form "${deleteTarget.title}".`);
            setDeleteTarget(null);
            router.reload({ only: ['forms', 'statusCounts', 'nav'] });
        } catch {
            toast.error('Network error while deleting form.');
        } finally {
            setDeleting(false);
        }
    };

    const isEmpty = forms.length === 0;

    return (
        <StudioLayout breadcrumbs={[{ label: 'Forms' }]} activeSection="forms">
            <Head title="Forms" />

            <div className="mx-auto w-full max-w-[1200px] px-4 py-6 sm:px-8">
                {/* Page Header (`F1` & `F2`) */}
                <div className="flex flex-wrap items-end justify-between gap-4">
                    <div>
                        <div className="text-[11px] font-semibold uppercase tracking-[0.6px] text-ink-muted">
                            Content
                        </div>
                        <h1 className="mt-0.5 text-[24px] font-semibold tracking-[-0.02em] text-ink">
                            Forms
                        </h1>
                        <p className="mt-0.5 text-[13.5px] text-ink-muted">
                            Collect submissions and route notifications
                        </p>
                    </div>

                    {!isEmpty && canCreate && (
                        <Button
                            type="button"
                            onClick={() => setCreateOpen(true)}
                            className="h-9 gap-1.5"
                        >
                            <Plus className="h-4 w-4" aria-hidden="true" />
                            <span>New form</span>
                        </Button>
                    )}
                </div>

                {/* Quiet Empty State (`F2`: `frame:zkb2ep8y93`) */}
                {isEmpty ? (
                    <div className="mt-6 flex min-h-[420px] flex-col items-center justify-center rounded-xl border border-border bg-surface px-6 py-16 text-center">
                        <div className="grid h-11 w-11 place-items-center rounded-xl border border-border bg-subtle text-ink-muted">
                            <Inbox className="h-5 w-5" strokeWidth={1.75} aria-hidden="true" />
                        </div>
                        <h2 className="mt-4 text-[15px] font-semibold text-ink">No forms yet</h2>
                        <p className="mt-1.5 max-w-[360px] text-[13px] leading-relaxed text-ink-muted">
                            Create a form to capture reader inquiries, RSVPs, or uploads without
                            wiring custom backends.
                        </p>
                        {canCreate && (
                            <Button
                                type="button"
                                onClick={() => setCreateOpen(true)}
                                className="mt-5 h-9 gap-1.5"
                            >
                                <Plus className="h-4 w-4" aria-hidden="true" />
                                <span>New form</span>
                            </Button>
                        )}
                    </div>
                ) : (
                    <>
                        {/* Filter Toolbar (`F1`) */}
                        <div className="mt-5 flex flex-wrap items-center gap-3">
                            <div className="relative w-full max-w-[260px]">
                                <Search
                                    className="pointer-events-none absolute top-1/2 left-2.5 h-3.5 w-3.5 -translate-y-1/2 text-ink-muted"
                                    aria-hidden="true"
                                />
                                <Input
                                    value={search}
                                    onChange={(e) => setSearch(e.target.value)}
                                    placeholder="Search forms"
                                    className="h-8 pl-8 text-[13px]"
                                />
                            </div>

                            <div
                                role="tablist"
                                aria-label="Filter forms by status"
                                className="inline-flex items-center rounded-md border border-border bg-subtle p-0.5"
                            >
                                {(
                                    [
                                        { key: 'all', label: 'All', count: statusCounts.all },
                                        { key: 'open', label: 'Open', count: statusCounts.open },
                                        {
                                            key: 'scheduled',
                                            label: 'Scheduled',
                                            count: statusCounts.scheduled,
                                        },
                                        {
                                            key: 'closed',
                                            label: 'Closed',
                                            count: statusCounts.closed,
                                        },
                                    ] as const
                                ).map((tab) => {
                                    const active = statusFilter === tab.key;
                                    return (
                                        <button
                                            key={tab.key}
                                            type="button"
                                            role="tab"
                                            aria-selected={active}
                                            onClick={() => setStatusFilter(tab.key)}
                                            className={cn(
                                                'inline-flex items-center gap-1.5 rounded-[5px] px-2.5 py-1 text-[12.5px] font-medium transition-colors',
                                                active
                                                    ? 'bg-surface text-ink shadow-xs'
                                                    : 'text-ink-muted hover:text-ink-secondary',
                                            )}
                                        >
                                            <span>{tab.label}</span>
                                            <span className="text-[11.5px] text-ink-muted tabular-nums">
                                                {tab.count}
                                            </span>
                                        </button>
                                    );
                                })}
                            </div>
                        </div>

                        {/* Compact 36px-row Table (`F1`) */}
                        <div className="mt-4 overflow-hidden rounded-xl border border-border bg-surface">
                            <div className="overflow-x-auto">
                                <table className="w-full border-collapse text-left text-[13px]">
                                    <thead>
                                        <tr className="border-b border-border bg-subtle/60 text-[11px] font-medium uppercase tracking-[0.5px] text-ink-muted">
                                            <th className="py-2.5 pr-3 pl-4 font-medium">Form</th>
                                            <th className="px-3 py-2.5 font-medium">
                                                Public address
                                            </th>
                                            <th className="px-3 py-2.5 font-medium">Status</th>
                                            <th className="px-3 py-2.5 text-right font-medium">
                                                Submissions
                                            </th>
                                            <th className="px-3 py-2.5 text-right font-medium">
                                                Unread
                                            </th>
                                            <th className="px-3 py-2.5 text-right font-medium">
                                                Last submission
                                            </th>
                                            <th className="py-2.5 pr-4 pl-3 text-right font-medium">
                                                <span className="sr-only">Actions</span>
                                            </th>
                                        </tr>
                                    </thead>
                                    <tbody className="divide-y divide-border">
                                        {filteredForms.length === 0 ? (
                                            <tr>
                                                <td
                                                    colSpan={7}
                                                    className="px-4 py-10 text-center text-[13px] text-ink-muted"
                                                >
                                                    No forms match your current filter.
                                                </td>
                                            </tr>
                                        ) : (
                                            filteredForms.map((form) => (
                                                <tr
                                                    key={form.handle}
                                                    className="h-10 transition-colors hover:bg-interactive-hover/60"
                                                >
                                                    <td className="py-2 pr-3 pl-4">
                                                        <Link
                                                            href={form.builderUrl}
                                                            className="inline-flex items-center gap-2 font-medium text-ink hover:text-signal-strong"
                                                        >
                                                            <Inbox
                                                                className="h-3.5 w-3.5 shrink-0 text-ink-muted"
                                                                strokeWidth={1.75}
                                                                aria-hidden="true"
                                                            />
                                                            <span>{form.title}</span>
                                                            <span className="font-mono text-[11.5px] font-normal text-ink-muted">
                                                                {form.handle}
                                                            </span>
                                                        </Link>
                                                    </td>
                                                    <td className="px-3 py-2">
                                                        {form.entryScoped ? (
                                                            <span className="inline-flex items-center gap-1.5 text-[12.5px] text-ink-secondary">
                                                                <FileText
                                                                    className="h-3.5 w-3.5 text-ink-muted"
                                                                    aria-hidden="true"
                                                                />
                                                                <span>Entry-scoped</span>
                                                            </span>
                                                        ) : form.publicPath ? (
                                                            <span className="inline-flex items-center rounded bg-subtle px-2 py-0.5 font-mono text-[11.5px] text-ink-secondary">
                                                                {form.publicPath}
                                                            </span>
                                                        ) : (
                                                            <span className="text-[12.5px] text-ink-muted">
                                                                No public address
                                                            </span>
                                                        )}
                                                    </td>
                                                    <td className="px-3 py-2">
                                                        <FormStatusBadge
                                                            status={form.runtimeStatus}
                                                        />
                                                    </td>
                                                    <td className="px-3 py-2 text-right font-mono text-[12.5px] text-ink tabular-nums">
                                                        {form.capMax != null ? (
                                                            <>
                                                                <span className="font-medium">
                                                                    {form.submissionsCount}
                                                                </span>
                                                                <span className="text-ink-muted">
                                                                    {' '}
                                                                    / {form.capMax}
                                                                </span>
                                                            </>
                                                        ) : (
                                                            form.submissionsCount
                                                        )}
                                                    </td>
                                                    <td className="px-3 py-2 text-right tabular-nums">
                                                        {form.unreadCount > 0 ? (
                                                            <span className="inline-flex items-center justify-end gap-1.5 font-medium text-ink">
                                                                <span
                                                                    className="h-1.5 w-1.5 rounded-full bg-signal"
                                                                    aria-hidden="true"
                                                                />
                                                                <span>{form.unreadCount}</span>
                                                            </span>
                                                        ) : (
                                                            <span className="text-ink-muted">0</span>
                                                        )}
                                                    </td>
                                                    <td className="px-3 py-2 text-right font-mono text-[12px] text-ink-muted">
                                                        {form.lastSubmissionRelative ?? '—'}
                                                    </td>
                                                    <td className="py-2 pr-4 pl-3 text-right">
                                                        <div className="inline-flex items-center justify-end gap-2">
                                                            {form.canViewSubmissions && (
                                                                <Link
                                                                    href={form.submissionsUrl}
                                                                    className="text-[12.5px] font-medium text-ink-secondary transition-colors hover:text-ink"
                                                                >
                                                                    Submissions
                                                                </Link>
                                                            )}
                                                            {form.canManage && (
                                                                <DropdownMenu>
                                                                    <DropdownMenuTrigger asChild>
                                                                        <button
                                                                            type="button"
                                                                            aria-label={`Actions for ${form.title}`}
                                                                            className="grid h-7 w-7 place-items-center rounded-md text-ink-muted hover:bg-interactive-hover hover:text-ink"
                                                                        >
                                                                            <MoreHorizontal className="h-4 w-4" />
                                                                        </button>
                                                                    </DropdownMenuTrigger>
                                                                    <DropdownMenuContent
                                                                        align="end"
                                                                        className="w-48"
                                                                    >
                                                                        <DropdownMenuItem
                                                                            onSelect={() =>
                                                                                router.visit(
                                                                                    form.builderUrl,
                                                                                )
                                                                            }
                                                                        >
                                                                            <Pencil className="mr-2 h-3.5 w-3.5" />
                                                                            Edit form
                                                                        </DropdownMenuItem>
                                                                        {form.publicPath && (
                                                                            <DropdownMenuItem
                                                                                onSelect={() =>
                                                                                    handleCopyUrl(
                                                                                        form,
                                                                                    )
                                                                                }
                                                                            >
                                                                                <Link2 className="mr-2 h-3.5 w-3.5" />
                                                                                Copy Automagic URL
                                                                            </DropdownMenuItem>
                                                                        )}
                                                                        <DropdownMenuItem
                                                                            onSelect={() =>
                                                                                handleDuplicate(
                                                                                    form,
                                                                                )
                                                                            }
                                                                        >
                                                                            <Copy className="mr-2 h-3.5 w-3.5" />
                                                                            Duplicate
                                                                        </DropdownMenuItem>
                                                                        <DropdownMenuSeparator />
                                                                        <DropdownMenuItem
                                                                            onSelect={() =>
                                                                                setDeleteTarget(
                                                                                    form,
                                                                                )
                                                                            }
                                                                            className="text-danger focus:text-danger"
                                                                        >
                                                                            <Trash2 className="mr-2 h-3.5 w-3.5" />
                                                                            Delete
                                                                        </DropdownMenuItem>
                                                                    </DropdownMenuContent>
                                                                </DropdownMenu>
                                                            )}
                                                        </div>
                                                    </td>
                                                </tr>
                                            ))
                                        )}
                                    </tbody>
                                </table>
                            </div>
                        </div>
                    </>
                )}
            </div>

            <CreateFormDialog
                open={createOpen}
                onOpenChange={setCreateOpen}
                cpPrefix={cpPrefix}
            />

            <AlertDialog
                open={Boolean(deleteTarget)}
                onOpenChange={(open) => {
                    if (!open && !deleting) setDeleteTarget(null);
                }}
            >
                <AlertDialogContent>
                    <AlertDialogHeader>
                        <AlertDialogTitle>Delete form “{deleteTarget?.title}”?</AlertDialogTitle>
                        <AlertDialogDescription>
                            This permanently deletes the form configuration, its Blueprint, and all{' '}
                            {deleteTarget?.submissionsCount ?? 0} stored submissions and uploaded
                            attachments. This action cannot be undone.
                        </AlertDialogDescription>
                    </AlertDialogHeader>
                    <AlertDialogFooter>
                        <AlertDialogCancel disabled={deleting}>Cancel</AlertDialogCancel>
                        <AlertDialogAction
                            onClick={(e) => {
                                e.preventDefault();
                                void handleConfirmDelete();
                            }}
                            disabled={deleting}
                            className="bg-danger text-white hover:bg-danger/90"
                        >
                            {deleting ? 'Deleting…' : 'Delete form'}
                        </AlertDialogAction>
                    </AlertDialogFooter>
                </AlertDialogContent>
            </AlertDialog>
        </StudioLayout>
    );
}
