import * as React from 'react';
import {
    ArrowDown,
    ArrowUp,
    CheckCircle2,
    Download,
    FileText,
    Loader2,
    Star,
    Trash2,
    X,
} from 'lucide-react';
import { toast } from 'sonner';
import { FormSlideout } from '@/components/forms/FormSlideout';
import { SubmissionDeliveryLog } from '@/components/forms/SubmissionDeliveryLog';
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
import { Input } from '@/components/ui/input';
import { Kbd } from '@/components/ui/kbd';
import { buildJsonHeaders, cpFetch } from '@/lib/csrf';
import { cn } from '@/lib/utils';
import type {
    SubmissionAnswerDto,
    SubmissionDetailResponseDto,
    SubmissionNoteRowDto,
} from '@/types/forms';

export interface SubmissionDetailSlideoutProps {
    open: boolean;
    cpPrefix: string;
    formHandle: string;
    submissionId: string | null;
    canManage: boolean;
    canDelete: boolean;
    onClose: () => void;
    onNavigate: (nextSubmissionId: string) => void;
    onMutated: () => void;
}

function AnswerValue({ answer }: { answer: SubmissionAnswerDto }) {
    if (answer.fieldType === 'number' && answer.displayMode === 'rating') {
        const val = Math.round(Number(answer.rawValue ?? 0));
        const max = Math.max(1, Math.min(10, answer.maxScale ?? 5));
        return (
            <div className="inline-flex items-center gap-1.5">
                <span className="inline-flex items-center gap-0.5 text-ink" aria-hidden="true">
                    {Array.from({ length: max }).map((_, i) => (
                        <Star
                            key={i}
                            className={cn(
                                'h-3.5 w-3.5',
                                i < val ? 'fill-ink text-ink' : 'text-ink-disabled',
                            )}
                        />
                    ))}
                </span>
                <span className="font-mono text-[12.5px] font-medium text-ink">
                    {val} / {max}
                </span>
            </div>
        );
    }

    if (answer.fieldType === 'toggle') {
        const accepted = answer.rawValue === true;
        return (
            <span
                className={cn(
                    'inline-flex items-center gap-1.5 text-[13px]',
                    accepted ? 'text-ink' : 'text-ink-muted',
                )}
            >
                {accepted && (
                    <CheckCircle2 className="h-3.5 w-3.5 text-published" aria-hidden="true" />
                )}
                <span>{answer.displayValue}</span>
            </span>
        );
    }

    if (answer.fieldType === 'select' || answer.fieldType === 'checkboxes') {
        return (
            <span className="inline-flex rounded bg-subtle px-2 py-0.5 text-[12px] font-medium text-ink">
                {answer.displayValue || '—'}
            </span>
        );
    }

    const looksMono =
        answer.handle.includes('email') ||
        answer.handle.includes('phone') ||
        answer.handle.includes('url');

    return (
        <div
            className={cn(
                'whitespace-pre-wrap break-words text-[13px] leading-relaxed text-ink',
                looksMono && 'font-mono text-[12.5px]',
            )}
        >
            {answer.displayValue || '—'}
        </div>
    );
}

/**
 * 560px Submission Detail slideout matching Paraframe `F11` (`frame:21q8ldvxyh`), backed by
 * Radix `Sheet` (`FormSlideout`) with `AbortController` race cancellation so rapid `J`/`K`
 * navigation can never mutate or delete a stale submission.
 */
export function SubmissionDetailSlideout({
    open,
    cpPrefix,
    formHandle,
    submissionId,
    canManage,
    canDelete,
    onClose,
    onNavigate,
    onMutated,
}: SubmissionDetailSlideoutProps) {
    const [detail, setDetail] = React.useState<SubmissionDetailResponseDto | null>(null);
    const [loading, setLoading] = React.useState(false);
    const [noteBody, setNoteBody] = React.useState('');
    const [savingNote, setSavingNote] = React.useState(false);
    const [mutating, setMutating] = React.useState(false);
    const [deleteOpen, setDeleteOpen] = React.useState(false);
    const [deleting, setDeleting] = React.useState(false);

    const activeDetail = detail && detail.submissionId === submissionId ? detail : null;
    const isSynced = Boolean(activeDetail && !loading);

    const fetchDetail = React.useCallback(
        async (targetId: string, signal?: AbortSignal) => {
            setLoading(true);
            try {
                const resp = await cpFetch(
                    `${cpPrefix}/forms/${formHandle}/submissions/${targetId}`,
                    { headers: { Accept: 'application/json' }, signal },
                );
                if (signal?.aborted) return;
                if (!resp.ok) {
                    toast.error('Could not load submission.');
                    return;
                }
                const data = (await resp.json()) as SubmissionDetailResponseDto;
                if (signal?.aborted) return;
                setDetail(data);
            } catch (err) {
                if ((err as { name?: string })?.name === 'AbortError' || signal?.aborted) return;
                toast.error('Network error while loading submission.');
            } finally {
                if (!signal?.aborted) setLoading(false);
            }
        },
        [cpPrefix, formHandle],
    );

    React.useEffect(() => {
        setDetail(null);
        setNoteBody('');
        setDeleteOpen(false);
        if (!open || !submissionId) {
            setLoading(false);
            return;
        }
        const controller = new AbortController();
        void fetchDetail(submissionId, controller.signal);
        return () => controller.abort();
    }, [fetchDetail, open, submissionId]);

    // `J` (next) / `K` (previous) keyboard navigation (`F11`). Ignored while delete dialog is open.
    React.useEffect(() => {
        if (!open || deleteOpen || deleting) return;
        const onKeyDown = (e: KeyboardEvent) => {
            const target = e.target as HTMLElement | null;
            const inInput =
                target &&
                (target.tagName === 'INPUT' ||
                    target.tagName === 'TEXTAREA' ||
                    target.tagName === 'SELECT' ||
                    target.isContentEditable);
            if (inInput || e.metaKey || e.ctrlKey || e.altKey) return;
            if (e.key.toLowerCase() === 'k' && activeDetail?.prevSubmissionId) {
                e.preventDefault();
                onNavigate(activeDetail.prevSubmissionId);
            } else if (e.key.toLowerCase() === 'j' && activeDetail?.nextSubmissionId) {
                e.preventDefault();
                onNavigate(activeDetail.nextSubmissionId);
            }
        };
        window.addEventListener('keydown', onKeyDown);
        return () => window.removeEventListener('keydown', onKeyDown);
    }, [
        activeDetail?.nextSubmissionId,
        activeDetail?.prevSubmissionId,
        deleteOpen,
        deleting,
        onNavigate,
        open,
    ]);

    const handleStatusChange = async (nextStatus: string) => {
        if (!canManage || !activeDetail || mutating) return;
        const targetId = activeDetail.submissionId;
        setMutating(true);
        try {
            const resp = await cpFetch(
                `${cpPrefix}/forms/${formHandle}/submissions/${targetId}/status`,
                {
                    method: 'PUT',
                    headers: buildJsonHeaders(),
                    body: JSON.stringify({ status: nextStatus }),
                },
            );
            if (!resp.ok) {
                toast.error('Could not update status.');
                return;
            }
            setDetail((prev) =>
                prev && prev.submissionId === targetId ? { ...prev, status: nextStatus } : prev,
            );
            onMutated();
        } catch {
            toast.error('Network error while updating status.');
        } finally {
            setMutating(false);
        }
    };

    const handleRescue = async () => {
        if (!canManage || !activeDetail || mutating) return;
        const targetId = activeDetail.submissionId;
        setMutating(true);
        try {
            const resp = await cpFetch(
                `${cpPrefix}/forms/${formHandle}/submissions/${targetId}/rescue`,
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
                    ? `Moved out of spam and queued ${data.dispatchedDeliveries} notification(s).`
                    : 'Moved out of spam.',
            );
            if (submissionId === targetId) {
                await fetchDetail(targetId);
            }
            onMutated();
        } catch {
            toast.error('Network error while rescuing submission.');
        } finally {
            setMutating(false);
        }
    };

    const handleAddNote = async (e: React.FormEvent) => {
        e.preventDefault();
        if (!canManage || !activeDetail || !noteBody.trim() || savingNote) return;
        const targetId = activeDetail.submissionId;
        setSavingNote(true);
        try {
            const resp = await cpFetch(
                `${cpPrefix}/forms/${formHandle}/submissions/${targetId}/notes`,
                {
                    method: 'POST',
                    headers: buildJsonHeaders(),
                    body: JSON.stringify({ body: noteBody.trim() }),
                },
            );
            const data = (await resp.json().catch(() => ({}))) as {
                note?: SubmissionNoteRowDto;
                message?: string;
            };
            if (!resp.ok || !data.note) {
                toast.error(data.message ?? 'Could not save note.');
                return;
            }
            setDetail((prev) =>
                prev && prev.submissionId === targetId
                    ? { ...prev, notes: [...prev.notes, data.note!] }
                    : prev,
            );
            setNoteBody('');
        } catch {
            toast.error('Network error while saving note.');
        } finally {
            setSavingNote(false);
        }
    };

    const handleRetryDelivery = async (deliveryId: string) => {
        if (!activeDetail) return;
        const targetId = activeDetail.submissionId;
        try {
            const resp = await cpFetch(
                `${cpPrefix}/forms/${formHandle}/deliveries/${deliveryId}/retry`,
                { method: 'POST', headers: buildJsonHeaders() },
            );
            const data = (await resp.json().catch(() => ({}))) as { message?: string };
            if (!resp.ok) {
                toast.error(data.message ?? 'Could not retry delivery.');
                return;
            }
            toast.success('Delivery queued for retry.');
            if (submissionId === targetId) {
                await fetchDetail(targetId);
            }
        } catch {
            toast.error('Network error while retrying delivery.');
        }
    };

    const handleConfirmDelete = async () => {
        if (!activeDetail || deleting) return;
        const targetId = activeDetail.submissionId;
        setDeleting(true);
        try {
            const resp = await cpFetch(
                `${cpPrefix}/forms/${formHandle}/submissions/${targetId}`,
                { method: 'DELETE', headers: buildJsonHeaders() },
            );
            if (!resp.ok) {
                toast.error('Could not delete submission.');
                return;
            }
            toast.success('Submission deleted.');
            setDeleteOpen(false);
            onClose();
            onMutated();
        } catch {
            toast.error('Network error while deleting submission.');
        } finally {
            setDeleting(false);
        }
    };

    const isOpen = open && Boolean(submissionId);

    return (
        <>
            <FormSlideout
                open={isOpen}
                onClose={onClose}
                title="Submission details"
                description="Inspect visitor answers, attachments, delivery log, and internal notes."
                preventClose={deleteOpen || deleting}
            >
                <div className="flex h-full flex-col">
                    {/* Header (`F11`) */}
                    <div className="flex h-13 shrink-0 items-center justify-between gap-2 border-b border-border px-4">
                        <div className="flex min-w-0 items-center gap-2">
                            <span className="truncate font-mono text-[12.5px] font-medium text-ink">
                                {submissionId?.slice(0, 14) ?? ''}
                            </span>
                            <div className="inline-flex items-center gap-1">
                                <button
                                    type="button"
                                    disabled={!activeDetail?.prevSubmissionId || loading}
                                    onClick={() =>
                                        activeDetail?.prevSubmissionId &&
                                        onNavigate(activeDetail.prevSubmissionId)
                                    }
                                    aria-label="Previous submission (K)"
                                    className="inline-flex h-7 items-center gap-1 rounded border border-border bg-surface px-1.5 text-xs text-ink-secondary hover:bg-subtle disabled:opacity-40"
                                >
                                    <ArrowUp className="h-3 w-3" />
                                    <Kbd>K</Kbd>
                                </button>
                                <button
                                    type="button"
                                    disabled={!activeDetail?.nextSubmissionId || loading}
                                    onClick={() =>
                                        activeDetail?.nextSubmissionId &&
                                        onNavigate(activeDetail.nextSubmissionId)
                                    }
                                    aria-label="Next submission (J)"
                                    className="inline-flex h-7 items-center gap-1 rounded border border-border bg-surface px-1.5 text-xs text-ink-secondary hover:bg-subtle disabled:opacity-40"
                                >
                                    <ArrowDown className="h-3 w-3" />
                                    <Kbd>J</Kbd>
                                </button>
                            </div>
                        </div>

                        <div className="flex shrink-0 items-center gap-1.5">
                            {isSynced && activeDetail && canManage && activeDetail.status !== 'spam' && (
                                <select
                                    aria-label="Submission status"
                                    disabled={mutating}
                                    value={activeDetail.status}
                                    onChange={(e) => void handleStatusChange(e.target.value)}
                                    className="h-7 rounded-md border border-border bg-surface px-2 text-xs font-medium capitalize text-ink"
                                >
                                    <option value="unread">Unread</option>
                                    <option value="read">Read</option>
                                    <option value="replied">Replied</option>
                                    <option value="archived">Archived</option>
                                </select>
                            )}

                            {isSynced &&
                                activeDetail &&
                                canManage &&
                                (activeDetail.status === 'spam' ? (
                                    <Button
                                        type="button"
                                        variant="outline"
                                        size="sm"
                                        disabled={mutating}
                                        className="h-7 px-2.5 text-xs"
                                        onClick={() => void handleRescue()}
                                    >
                                        Not spam
                                    </Button>
                                ) : (
                                    <Button
                                        type="button"
                                        variant="outline"
                                        size="sm"
                                        disabled={mutating}
                                        className="h-7 px-2.5 text-xs"
                                        onClick={() => void handleStatusChange('spam')}
                                    >
                                        Mark spam
                                    </Button>
                                ))}

                            {isSynced && activeDetail && canDelete && (
                                <button
                                    type="button"
                                    disabled={deleting}
                                    onClick={() => setDeleteOpen(true)}
                                    aria-label="Delete submission"
                                    className="grid h-7 w-7 place-items-center rounded text-danger hover:bg-danger-soft disabled:opacity-40"
                                >
                                    <Trash2 className="h-3.5 w-3.5" />
                                </button>
                            )}

                            <button
                                type="button"
                                onClick={onClose}
                                aria-label="Close submission detail"
                                className="grid h-7 w-7 place-items-center rounded text-ink-muted hover:bg-interactive-hover hover:text-ink"
                            >
                                <X className="h-4 w-4" />
                            </button>
                        </div>
                    </div>

                    {/* Body */}
                    <div className="flex-1 space-y-5 overflow-y-auto px-5 py-4">
                        {loading || !activeDetail ? (
                            <div className="flex items-center justify-center py-16 text-sm text-ink-muted">
                                <Loader2 className="mr-2 h-4 w-4 animate-spin" />
                                Loading submission…
                            </div>
                        ) : (
                            <>
                                {/* Answers (`F11`) */}
                                <section className="space-y-2.5">
                                    <h3 className="text-[12.5px] font-semibold text-ink">Answers</h3>
                                    <dl className="space-y-2.5">
                                        {activeDetail.answers.map((ans) => (
                                            <div
                                                key={ans.handle}
                                                className="grid grid-cols-[110px_1fr] items-start gap-3"
                                            >
                                                <dt className="pt-0.5 text-[12.5px] text-ink-muted">
                                                    {ans.label}
                                                </dt>
                                                <dd className="min-w-0">
                                                    <AnswerValue answer={ans} />
                                                </dd>
                                            </div>
                                        ))}
                                    </dl>
                                </section>

                                {/* Attachments (`F11`) */}
                                {activeDetail.attachments.length > 0 && (
                                    <section className="space-y-2 border-t border-border pt-4">
                                        <h3 className="text-[12.5px] font-semibold text-ink">
                                            Attachments
                                        </h3>
                                        <div className="space-y-2">
                                            {activeDetail.attachments.map((file) => (
                                                <div
                                                    key={file.fileId}
                                                    className="flex items-center justify-between gap-3 rounded-lg border border-border bg-surface px-3.5 py-2.5"
                                                >
                                                    <div className="flex min-w-0 items-center gap-2.5">
                                                        <FileText className="h-4 w-4 shrink-0 text-ink-muted" />
                                                        <div className="min-w-0">
                                                            <div className="truncate text-[13px] font-medium text-ink">
                                                                {file.originalName}
                                                            </div>
                                                            <div className="font-mono text-[11px] text-ink-muted">
                                                                {file.sizeLabel} · {file.kindLabel}
                                                                {file.deleted ? ' · Removed' : ''}
                                                            </div>
                                                        </div>
                                                    </div>
                                                    {!file.deleted && (
                                                        <Button
                                                            type="button"
                                                            variant="outline"
                                                            size="sm"
                                                            className="h-7 gap-1.5 text-xs"
                                                            asChild
                                                        >
                                                            <a href={file.downloadUrl}>
                                                                <Download className="h-3.5 w-3.5" />
                                                                Download
                                                            </a>
                                                        </Button>
                                                    )}
                                                </div>
                                            ))}
                                        </div>
                                    </section>
                                )}

                                {/* Context metadata (`F11`) */}
                                <section className="space-y-2 border-t border-border pt-4">
                                    <h3 className="text-[12.5px] font-semibold text-ink">Context</h3>
                                    <dl className="grid grid-cols-2 gap-x-4 gap-y-1.5 text-[12px]">
                                        <div className="flex items-center gap-2">
                                            <dt className="w-16 shrink-0 text-ink-muted">Site</dt>
                                            <dd className="truncate text-ink">
                                                {activeDetail.context.site}
                                            </dd>
                                        </div>
                                        <div className="flex items-center gap-2">
                                            <dt className="w-16 shrink-0 text-ink-muted">Page</dt>
                                            <dd className="truncate font-mono text-ink">
                                                {activeDetail.context.originUri ?? '—'}
                                            </dd>
                                        </div>
                                        <div className="flex items-center gap-2">
                                            <dt className="w-16 shrink-0 text-ink-muted">IP</dt>
                                            <dd className="truncate font-mono text-ink-secondary">
                                                {activeDetail.context.ipDisplay ?? 'Not stored'}
                                            </dd>
                                        </div>
                                        <div className="flex items-center gap-2">
                                            <dt className="w-16 shrink-0 text-ink-muted">
                                                Submitted
                                            </dt>
                                            <dd className="truncate font-mono text-ink-secondary">
                                                {activeDetail.context.submittedLabel}
                                            </dd>
                                        </div>
                                        {activeDetail.context.entryTitle && (
                                            <div className="col-span-2 flex items-center gap-2">
                                                <dt className="w-16 shrink-0 text-ink-muted">
                                                    Entry
                                                </dt>
                                                <dd className="truncate text-ink">
                                                    {activeDetail.context.entryTitle}
                                                </dd>
                                            </div>
                                        )}
                                    </dl>
                                </section>

                                {/* Deliveries (`F11`) */}
                                <SubmissionDeliveryLog
                                    deliveries={activeDetail.deliveries}
                                    onRetry={handleRetryDelivery}
                                />

                                {/* Internal notes (`F11`) */}
                                <section className="space-y-3 border-t border-border pt-4">
                                    <h3 className="text-[12.5px] font-semibold text-ink">
                                        Internal notes
                                    </h3>
                                    {activeDetail.notes.length > 0 && (
                                        <div className="space-y-3">
                                            {activeDetail.notes.map((n) => (
                                                <div key={n.id} className="flex items-start gap-2.5">
                                                    <span className="grid h-6 w-6 shrink-0 place-items-center rounded-full bg-subtle text-[10px] font-semibold text-ink-secondary">
                                                        {n.authorInitials}
                                                    </span>
                                                    <div className="min-w-0 flex-1">
                                                        <div className="flex items-center gap-1.5 text-[12px]">
                                                            <span className="font-medium text-ink">
                                                                {n.authorName}
                                                            </span>
                                                            <span className="font-mono text-[11px] text-ink-muted">
                                                                {n.relativeTime}
                                                            </span>
                                                        </div>
                                                        <p className="mt-0.5 text-[13px] leading-snug text-ink-secondary">
                                                            {n.body}
                                                        </p>
                                                    </div>
                                                </div>
                                            ))}
                                        </div>
                                    )}

                                    {canManage && (
                                        <form onSubmit={handleAddNote} className="flex gap-2">
                                            <Input
                                                value={noteBody}
                                                onChange={(e) => setNoteBody(e.target.value)}
                                                placeholder="Add internal note…"
                                                className="h-9 text-[13px]"
                                            />
                                            {noteBody.trim().length > 0 && (
                                                <Button
                                                    type="submit"
                                                    size="sm"
                                                    disabled={savingNote}
                                                >
                                                    {savingNote ? 'Saving…' : 'Add'}
                                                </Button>
                                            )}
                                        </form>
                                    )}
                                </section>
                            </>
                        )}
                    </div>
                </div>
            </FormSlideout>

            <AlertDialog
                open={deleteOpen}
                onOpenChange={(next) => {
                    if (!deleting) setDeleteOpen(next);
                }}
            >
                <AlertDialogContent>
                    <AlertDialogHeader>
                        <AlertDialogTitle>Delete submission?</AlertDialogTitle>
                        <AlertDialogDescription>
                            This permanently deletes submission{' '}
                            <code className="font-mono">{activeDetail?.submissionId}</code> and any
                            attached files.
                        </AlertDialogDescription>
                    </AlertDialogHeader>
                    <AlertDialogFooter>
                        <AlertDialogCancel disabled={deleting}>Cancel</AlertDialogCancel>
                        <AlertDialogAction
                            disabled={deleting || !activeDetail}
                            onClick={(e) => {
                                e.preventDefault();
                                void handleConfirmDelete();
                            }}
                            className="bg-danger text-white hover:bg-danger/90"
                        >
                            {deleting ? 'Deleting…' : 'Delete'}
                        </AlertDialogAction>
                    </AlertDialogFooter>
                </AlertDialogContent>
            </AlertDialog>
        </>
    );
}
