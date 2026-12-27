import * as React from 'react';
import {
    AlertTriangle,
    ChevronDown,
    ChevronUp,
    FileClock,
    Globe2,
    History,
    X,
} from 'lucide-react';
import { AiIcon } from '@/components/icons/AiIcon';
import { toast } from 'sonner';
import {
    buildEntryFieldDiffs,
    FieldDiffViewer,
    valuesDeepEqual,
    type DiffViewMode,
} from '@/components/studio/FieldDiffViewer';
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
import { Kbd } from '@/components/ui/kbd';
import { Sheet, SheetContent, SheetDescription, SheetTitle } from '@/components/ui/sheet';
import { buildCsrfHeaders, buildJsonHeaders, cpFetch, resolveCpPrefixFromDom } from '@/lib/csrf';
import { cn } from '@/lib/utils';
import type { ProvisionalAutosave, ResolvedFieldDef } from '@/types/blueprint';

export interface RevisionItemDto {
    id: number;
    number: number;
    contentHash: string;
    shortHash: string;
    status: string;
    origin: 'human' | 'mcp' | string;
    authorName: string;
    authorInitials: string;
    message?: string | null;
    isCurrent: boolean;
    createdAt: string;
    createdLabel: string;
    createdRelative: string;
    slug: string;
    publishedAt?: string | null;
    data: Record<string, unknown>;
    bodyMarkdown: string;
}

export interface CurrentEntrySnapshotDto {
    id: string;
    slug: string;
    status: string;
    publishedAt?: string | null;
    updatedAt: string;
    updatedLabel: string;
    updatedBy?: string | null;
    etag: string;
    shortHash: string;
    data: Record<string, unknown>;
    bodyMarkdown: string;
}

export interface RevisionsIndexResponse {
    entryId: string;
    collection: string;
    site: string;
    siteDomain: string;
    current: CurrentEntrySnapshotDto;
    revisions: RevisionItemDto[];
    totalSnapshots: number;
    nextRevisionNumber: number;
    autosave: ProvisionalAutosave | null;
    canEdit: boolean;
    canPublish: boolean;
    canRestore: boolean;
}

export interface RestoredEntryPayload {
    ok: boolean;
    id: string;
    etag: string;
    status: string;
    publishedAt?: string | null;
    updatedAt: string;
    updatedLabel: string;
    updatedBy?: string | null;
    data: Record<string, unknown>;
    bodyMarkdown: string;
    restoredFromRevisionId: number;
    restoredFromNumber: number;
    newRevisionId: number;
    newRevisionNumber: number;
    autosaveReplaced: boolean;
    message: string;
}

export interface RevisionsDrawerProps {
    open: boolean;
    onOpenChange: (open: boolean) => void;
    entryId: string | null | undefined;
    blueprintFields: readonly ResolvedFieldDef[];
    cpPrefix?: string;
    /** Optional initial data injection for deterministic Vitest tests. */
    initialResponse?: RevisionsIndexResponse | null;
    /** Optional fetch override for deterministic unit tests. */
    fetchImpl?: typeof fetch;
    /** Called after a revision is restored on disk so `Entries/Edit` refreshes form state & ETag. */
    onRestored?: (payload: RestoredEntryPayload) => void;
    /** Called when the user discards their provisional auto-save from inside the drawer. */
    onAutosaveDiscarded?: () => void;
    /** Optional callback to resume the active provisional auto-save into the editor form. */
    onResumeAutosave?: (autosave: ProvisionalAutosave) => void;
}

const INITIAL_VISIBLE_SNAPSHOTS = 4;

function formatNaturalFieldList(handles: readonly string[]): string {
    if (handles.length === 0) return 'entry content';
    if (handles.length === 1) return `The ${handles[0]} goes`;
    if (handles.length === 2) return `The ${handles[0]} and ${handles[1]} go`;
    const head = handles.slice(0, -1).join(', ');
    const tail = handles[handles.length - 1];
    return `The ${head} and ${tail} go`;
}

function statusDisplayLabel(status: string): string {
    switch (status.toLowerCase()) {
        case 'published':
            return 'Published';
        case 'in_review':
            return 'In Review';
        case 'scheduled':
            return 'Scheduled';
        case 'archived':
            return 'Archived';
        default:
            return 'Draft';
    }
}

/**
 * Right-edge Revisions & Provisional Auto-Save Drawer (`T5.5`).
 *
 * Implements Paraframe `frame:gf41rk97bi` (680px drawer, timeline, Side-by-Side/Unified toggle,
 * provisional auto-save banner, `FieldDiffViewer`, footer with one-line comparison label + hash)
 * and `frame:2pbre0d4qv` (480px restore confirm dialog with amber consequence warnings).
 */
export function RevisionsDrawer({
    open,
    onOpenChange,
    entryId,
    blueprintFields,
    cpPrefix = resolveCpPrefixFromDom(),
    initialResponse = null,
    fetchImpl,
    onRestored,
    onAutosaveDiscarded,
    onResumeAutosave,
}: RevisionsDrawerProps) {
    const normalizedPrefix = cpPrefix.replace(/\/+$/, '');
    const doFetch = fetchImpl ?? globalThis.fetch;

    const [loading, setLoading] = React.useState(false);
    const [loadError, setLoadError] = React.useState<string | null>(null);
    const [payload, setPayload] = React.useState<RevisionsIndexResponse | null>(initialResponse);
    const [selectedRevId, setSelectedRevId] = React.useState<number | null>(null);
    const [viewMode, setViewMode] = React.useState<DiffViewMode>('side-by-side');
    const [showAllSnapshots, setShowAllSnapshots] = React.useState(false);
    const [confirmOpen, setConfirmOpen] = React.useState(false);
    const [restoring, setRestoring] = React.useState(false);
    const [discardingAutosave, setDiscardingAutosave] = React.useState(false);
    const fetchAbortRef = React.useRef<AbortController | null>(null);
    const mountedRef = React.useRef(true);

    React.useEffect(() => {
        mountedRef.current = true;
        return () => {
            mountedRef.current = false;
            fetchAbortRef.current?.abort();
        };
    }, []);

    const pickDefaultSelection = React.useCallback((res: RevisionsIndexResponse): number | null => {
        if (res.revisions.length === 0) return null;
        // Prefer selecting the most recent non-current revision so editors immediately see a diff
        // (`frame:gf41rk97bi`: Rev #11 selected against Current #12).
        const firstHistorical = res.revisions.find((r) => !r.isCurrent);
        return firstHistorical ? firstHistorical.id : res.revisions[0].id;
    }, []);

    const fetchRevisions = React.useCallback(async () => {
        if (!entryId) return;
        fetchAbortRef.current?.abort();
        const controller = new AbortController();
        fetchAbortRef.current = controller;
        setLoading(true);
        setLoadError(null);
        try {
            const res = await doFetch(
                `${normalizedPrefix}/entries/${encodeURIComponent(entryId)}/revisions`,
                {
                    method: 'GET',
                    credentials: 'same-origin',
                    headers: {
                        Accept: 'application/json',
                        'X-Requested-With': 'XMLHttpRequest',
                    },
                    signal: controller.signal,
                },
            );
            if (!res.ok) {
                throw new Error(`Could not load revisions (HTTP ${res.status}).`);
            }
            const data = (await res.json()) as RevisionsIndexResponse;
            if (!mountedRef.current || controller.signal.aborted) {
                return;
            }
            setPayload(data);
            setSelectedRevId((prev) => {
                if (prev !== null && data.revisions.some((r) => r.id === prev)) {
                    return prev;
                }
                return pickDefaultSelection(data);
            });
        } catch (error) {
            if (
                !mountedRef.current ||
                controller.signal.aborted ||
                (error as { name?: string })?.name === 'AbortError'
            ) {
                return;
            }
            setLoadError(
                error instanceof Error ? error.message : 'Unable to load revision history.',
            );
        } finally {
            if (mountedRef.current && !controller.signal.aborted) {
                setLoading(false);
            }
        }
    }, [doFetch, entryId, normalizedPrefix, pickDefaultSelection]);

    React.useEffect(() => {
        if (!open) {
            fetchAbortRef.current?.abort();
            setConfirmOpen(false);
            return;
        }
        if (initialResponse) {
            setPayload(initialResponse);
            setSelectedRevId((prev) => prev ?? pickDefaultSelection(initialResponse));
            return;
        }
        void fetchRevisions();
        return () => {
            fetchAbortRef.current?.abort();
        };
    }, [fetchRevisions, initialResponse, open, pickDefaultSelection]);

    const revisions = payload?.revisions ?? [];
    const visibleRevisions = showAllSnapshots
        ? revisions
        : revisions.slice(0, INITIAL_VISIBLE_SNAPSHOTS);
    const hiddenCount = Math.max(0, revisions.length - visibleRevisions.length);

    const selectedRevision =
        revisions.find((r) => r.id === selectedRevId) ?? revisions[0] ?? null;
    const latestRevision = revisions[0] ?? null;
    const currentSnapshot = payload?.current ?? null;
    const autosave = payload?.autosave ?? null;

    const fieldDiffs = React.useMemo(() => {
        if (!selectedRevision || !currentSnapshot) return [];
        return buildEntryFieldDiffs({
            leftData: selectedRevision.data ?? {},
            rightData: currentSnapshot.data ?? {},
            leftBodyMarkdown: selectedRevision.bodyMarkdown,
            rightBodyMarkdown: currentSnapshot.bodyMarkdown,
            blueprintFields,
        });
    }, [blueprintFields, currentSnapshot, selectedRevision]);

    const changedFieldHandles = React.useMemo(
        () =>
            fieldDiffs
                .filter((f) => !valuesDeepEqual(f.leftValue, f.rightValue))
                .map((f) => (f.handle === 'body_markdown' ? 'body' : f.handle)),
        [fieldDiffs],
    );

    const handleDiscardAutosave = async () => {
        if (!entryId || discardingAutosave) return;
        setDiscardingAutosave(true);
        try {
            const res = await cpFetch(
                `${normalizedPrefix}/entries/${encodeURIComponent(entryId)}/autosave`,
                {
                    method: 'DELETE',
                    credentials: 'same-origin',
                    headers: {
                        Accept: 'application/json',
                        'X-Requested-With': 'XMLHttpRequest',
                        ...buildCsrfHeaders(),
                    },
                },
                { fetchImpl, cpPrefix: normalizedPrefix },
            );
            if (!res.ok) {
                throw new Error(`Failed to discard auto-save (HTTP ${res.status}).`);
            }
            setPayload((prev) => (prev ? { ...prev, autosave: null } : prev));
            onAutosaveDiscarded?.();
            toast('Provisional auto-save discarded.');
        } catch (error) {
            toast.error(
                error instanceof Error ? error.message : 'Unable to discard provisional auto-save.',
            );
        } finally {
            setDiscardingAutosave(false);
        }
    };

    const handleConfirmRestore = async () => {
        if (!entryId || !selectedRevision || !currentSnapshot || restoring) return;
        setRestoring(true);
        try {
            const res = await cpFetch(
                `${normalizedPrefix}/entries/${encodeURIComponent(entryId)}/revisions/${selectedRevision.id}/restore`,
                {
                    method: 'POST',
                    credentials: 'same-origin',
                    headers: buildJsonHeaders(),
                    body: JSON.stringify({
                        expectedEtag: currentSnapshot.etag,
                    }),
                },
                { fetchImpl, cpPrefix: normalizedPrefix },
            );
            const body = (await res.json().catch(() => null)) as
                | RestoredEntryPayload
                | { message?: string }
                | null;
            if (!res.ok) {
                const msg =
                    (body && 'message' in body && body.message) ||
                    `Could not restore revision (HTTP ${res.status}).`;
                toast.error(msg);
                return;
            }
            const restored = body as RestoredEntryPayload;
            setConfirmOpen(false);
            toast.success(restored.message);
            onRestored?.(restored);
            onOpenChange(false);
        } catch (error) {
            toast.error(
                error instanceof Error ? error.message : 'Unable to restore revision.',
            );
        } finally {
            setRestoring(false);
        }
    };

    const isPublished = currentSnapshot?.status === 'published';
    const currentLabel = latestRevision
        ? `Current (#${latestRevision.number})`
        : 'Current';
    const canRestoreSelected = Boolean(
        payload?.canRestore && selectedRevision && !selectedRevision.isCurrent,
    );

    return (
        <>
            <Sheet open={open} onOpenChange={onOpenChange}>
                <SheetContent
                    side="right"
                    hideCloseButton
                    data-testid="revisions-drawer"
                    className="w-full max-w-[680px] rounded-l-lg p-0"
                >
                    <SheetTitle className="sr-only">Revisions</SheetTitle>
                    <SheetDescription className="sr-only">
                        Inspect immutable revision snapshots, compare field-by-field differences, and
                        restore prior content safely.
                    </SheetDescription>

                    {/* 56px Drawer Header (`frame:gf41rk97bi`) */}
                    <div className="flex h-14 shrink-0 items-center justify-between gap-3 border-b border-border bg-surface px-4">
                        <div className="flex min-w-0 items-center gap-2">
                            <History
                                className="h-4 w-4 shrink-0 text-ink-secondary"
                                strokeWidth={1.5}
                                aria-hidden="true"
                            />
                            <h2 className="text-[15px] font-semibold text-ink">Revisions</h2>
                            {payload && (
                                <span className="rounded-sm border border-border bg-subtle px-1.5 py-0.5 font-mono text-[11px] text-ink-secondary tabular-nums">
                                    {payload.totalSnapshots}{' '}
                                    {payload.totalSnapshots === 1 ? 'snapshot' : 'snapshots'}
                                </span>
                            )}
                        </div>

                        <div className="flex shrink-0 items-center gap-2">
                            {/* Side-by-side / Unified Toggle */}
                            <div
                                role="group"
                                aria-label="Diff layout"
                                className="inline-flex items-center rounded-md border border-border bg-subtle p-0.5 text-xs"
                            >
                                <button
                                    type="button"
                                    aria-pressed={viewMode === 'side-by-side'}
                                    onClick={() => setViewMode('side-by-side')}
                                    className={cn(
                                        'rounded-sm px-2.5 py-1 font-medium transition-colors cursor-pointer',
                                        viewMode === 'side-by-side'
                                            ? 'bg-surface text-ink shadow-sm'
                                            : 'text-ink-muted hover:text-ink',
                                    )}
                                >
                                    Side-by-side
                                </button>
                                <button
                                    type="button"
                                    aria-pressed={viewMode === 'unified'}
                                    onClick={() => setViewMode('unified')}
                                    className={cn(
                                        'rounded-sm px-2.5 py-1 font-medium transition-colors cursor-pointer',
                                        viewMode === 'unified'
                                            ? 'bg-surface text-ink shadow-sm'
                                            : 'text-ink-muted hover:text-ink',
                                    )}
                                >
                                    Unified
                                </button>
                            </div>

                            <button
                                type="button"
                                aria-label="Close revisions"
                                onClick={() => onOpenChange(false)}
                                className="inline-flex h-8 w-8 items-center justify-center rounded-md text-ink-secondary transition-colors hover:bg-subtle hover:text-ink cursor-pointer"
                            >
                                <X className="h-4 w-4" strokeWidth={1.5} aria-hidden="true" />
                            </button>
                            <Kbd>Esc</Kbd>
                        </div>
                    </div>

                    {/* Provisional Auto-Save Strip (`frame:gf41rk97bi`) */}
                    {autosave && (
                        <div
                            data-testid="revisions-autosave-banner"
                            className="flex shrink-0 items-center justify-between gap-3 border-b border-border bg-subtle px-4 py-2 text-xs"
                        >
                            <div className="flex min-w-0 items-center gap-2 text-ink-secondary">
                                <FileClock
                                    className="h-3.5 w-3.5 shrink-0 text-ink-muted"
                                    strokeWidth={1.5}
                                    aria-hidden="true"
                                />
                                <span className="truncate">
                                    Provisional draft auto-saved {autosave.updatedRelative} (not yet
                                    published)
                                </span>
                            </div>
                            <div className="flex shrink-0 items-center gap-2.5">
                                {onResumeAutosave && (
                                    <button
                                        type="button"
                                        onClick={() => {
                                            onResumeAutosave(autosave);
                                            onOpenChange(false);
                                        }}
                                        className="font-medium text-ink underline decoration-signal-strong underline-offset-2 transition-colors hover:decoration-signal cursor-pointer"
                                    >
                                        Resume draft
                                    </button>
                                )}
                                <button
                                    type="button"
                                    disabled={discardingAutosave}
                                    onClick={() => void handleDiscardAutosave()}
                                    className="font-medium text-ink-secondary transition-colors hover:text-ink disabled:opacity-50 cursor-pointer"
                                >
                                    {discardingAutosave ? 'Discarding…' : 'Discard auto-save'}
                                </button>
                            </div>
                        </div>
                    )}

                    {/* Drawer Main Body: Left Timeline + Right Field Diffs */}
                    {loading && !payload ? (
                        <div className="flex flex-1 items-center justify-center p-8 text-sm text-ink-muted">
                            Loading revisions…
                        </div>
                    ) : loadError ? (
                        <div className="flex flex-1 flex-col items-center justify-center gap-3 p-8 text-center">
                            <AlertTriangle
                                className="h-5 w-5 text-danger"
                                strokeWidth={1.5}
                                aria-hidden="true"
                            />
                            <p className="text-sm text-ink-secondary">{loadError}</p>
                            <Button
                                type="button"
                                variant="secondary"
                                size="sm"
                                onClick={() => void fetchRevisions()}
                            >
                                Try again
                            </Button>
                        </div>
                    ) : revisions.length === 0 ? (
                        <div className="flex flex-1 flex-col items-center justify-center gap-2.5 p-10 text-center">
                            <History
                                className="h-6 w-6 text-ink-muted"
                                strokeWidth={1.5}
                                aria-hidden="true"
                            />
                            <p className="max-w-xs text-sm text-ink-secondary">
                                No immutable snapshots recorded yet. Save this entry to capture its
                                first revision.
                            </p>
                        </div>
                    ) : (
                        <div className="flex min-h-0 flex-1 overflow-hidden">
                            {/* Left Revision Timeline (`w-[216px]`) */}
                            <div
                                role="listbox"
                                aria-label="Revision snapshots"
                                className="w-[216px] shrink-0 overflow-y-auto border-r border-border bg-surface py-2"
                            >
                                <div className="relative">
                                    <span
                                        aria-hidden="true"
                                        className="pointer-events-none absolute bottom-4 left-[17px] top-4 w-px bg-border"
                                    />
                                    {visibleRevisions.map((rev) => {
                                        const isSelected = selectedRevision?.id === rev.id;
                                        return (
                                            <button
                                                key={rev.id}
                                                type="button"
                                                role="option"
                                                aria-selected={isSelected}
                                                onClick={() => setSelectedRevId(rev.id)}
                                                className={cn(
                                                    'relative flex w-full flex-col gap-1.5 py-2.5 pl-8 pr-3 text-left transition-colors cursor-pointer',
                                                    isSelected
                                                        ? 'bg-row-selected shadow-[inset_3px_0_0_0_var(--signal)]'
                                                        : 'hover:bg-subtle/40',
                                                )}
                                            >
                                                <span
                                                    aria-hidden="true"
                                                    className={cn(
                                                        'absolute left-[14px] top-[15px] h-[7px] w-[7px] rounded-full',
                                                        isSelected
                                                            ? 'bg-ink ring-2 ring-surface'
                                                            : 'border border-border-strong bg-surface',
                                                    )}
                                                />

                                                <div className="flex items-baseline justify-between gap-2">
                                                    <span className="text-[13px] font-semibold text-ink tabular-nums">
                                                        Rev #{rev.number}
                                                    </span>
                                                    <span className="shrink-0 text-[11px] text-ink-muted tabular-nums">
                                                        {rev.createdLabel}
                                                    </span>
                                                </div>

                                                <div className="flex flex-wrap items-center gap-1.5">
                                                    <StatusChip status={rev.status} />
                                                    {rev.isCurrent && (
                                                        <span className="rounded-sm border border-border bg-surface px-1.5 py-0.5 text-[10px] font-medium leading-none text-ink-secondary">
                                                            Current
                                                        </span>
                                                    )}
                                                    {rev.origin === 'mcp' && (
                                                        <span className="rounded-sm bg-ai px-1.5 py-0.5 text-[10px] font-semibold leading-none text-on-ai">
                                                            MCP
                                                        </span>
                                                    )}
                                                </div>

                                                <div className="flex items-center gap-1.5 pt-0.5">
                                                    <span
                                                        aria-hidden="true"
                                                        className={cn(
                                                            'grid h-4 w-4 shrink-0 place-items-center rounded-full border text-[9px] font-semibold',
                                                            rev.origin === 'mcp'
                                                                ? 'border-ai-border bg-ai-soft text-ai'
                                                                : 'border-border bg-subtle text-ink-secondary',
                                                        )}
                                                    >
                                                        {rev.origin === 'mcp' ? (
                                                            <AiIcon
                                                                className="h-2.5 w-2.5"
                                                                strokeWidth={1.75}
                                                            />
                                                        ) : (
                                                            rev.authorInitials
                                                        )}
                                                    </span>
                                                    <span className="truncate text-xs text-ink-secondary">
                                                        {rev.authorName}
                                                    </span>
                                                </div>
                                            </button>
                                        );
                                    })}
                                </div>

                                {revisions.length > INITIAL_VISIBLE_SNAPSHOTS && (
                                    <button
                                        type="button"
                                        onClick={() => setShowAllSnapshots((prev) => !prev)}
                                        className="mt-1 flex w-full items-center gap-1.5 px-4 py-2 text-xs font-medium text-ink-muted transition-colors hover:text-ink cursor-pointer"
                                    >
                                        {showAllSnapshots ? (
                                            <>
                                                <ChevronUp
                                                    className="h-3.5 w-3.5"
                                                    strokeWidth={1.5}
                                                    aria-hidden="true"
                                                />
                                                <span>Show fewer snapshots</span>
                                            </>
                                        ) : (
                                            <>
                                                <ChevronDown
                                                    className="h-3.5 w-3.5"
                                                    strokeWidth={1.5}
                                                    aria-hidden="true"
                                                />
                                                <span>
                                                    Show {hiddenCount} earlier{' '}
                                                    {hiddenCount === 1 ? 'snapshot' : 'snapshots'}
                                                </span>
                                            </>
                                        )}
                                    </button>
                                )}
                            </div>

                            {/* Right Field Diff Pane */}
                            <div className="min-w-0 flex-1 overflow-y-auto bg-canvas/60 p-4">
                                {selectedRevision && selectedRevision.isCurrent ? (
                                    <div className="space-y-3 rounded-md border border-border bg-surface p-5">
                                        <div className="flex items-center justify-between gap-2">
                                            <span className="text-sm font-semibold text-ink">
                                                Rev #{selectedRevision.number} is the current saved
                                                snapshot
                                            </span>
                                            <code className="rounded-sm border border-border bg-subtle px-1.5 py-0.5 font-mono text-[11px] text-ink-secondary">
                                                {selectedRevision.shortHash}
                                            </code>
                                        </div>
                                        <p className="text-xs leading-relaxed text-ink-secondary">
                                            Select an earlier snapshot on the left to inspect
                                            field-by-field changes or restore previous content.
                                        </p>
                                    </div>
                                ) : selectedRevision ? (
                                    <FieldDiffViewer
                                        fields={fieldDiffs}
                                        leftLabel={`Rev #${selectedRevision.number}`}
                                        rightLabel={currentLabel}
                                        leftLegend={`Only in Rev #${selectedRevision.number}`}
                                        rightLegend="Only in Current"
                                        viewMode={viewMode}
                                        emptyMessage={`Rev #${selectedRevision.number} has the same field content as Current.`}
                                    />
                                ) : null}
                            </div>
                        </div>
                    )}

                    {/* Drawer Footer (`frame:gf41rk97bi`: single-line comparison label + hash) */}
                    {payload && selectedRevision && (
                        <div className="flex shrink-0 items-center justify-between gap-3 border-t border-border bg-surface px-4 py-3">
                            <div className="min-w-0 space-y-0.5">
                                <div className="flex items-center gap-2 whitespace-nowrap text-xs font-medium text-ink">
                                    <span>
                                        {selectedRevision.isCurrent
                                            ? `Viewing current (#${selectedRevision.number})`
                                            : `Comparing #${selectedRevision.number} with current`}
                                    </span>
                                    <code className="rounded-sm border border-border bg-subtle px-1.5 py-0.5 font-mono text-[11px] font-normal text-ink-secondary">
                                        {selectedRevision.shortHash}
                                    </code>
                                </div>
                                <p className="truncate text-[11.5px] text-ink-muted">
                                    Restoring asks first and adds Rev #{payload.nextRevisionNumber}.
                                    No snapshot is deleted.
                                </p>
                            </div>

                            <Button
                                type="button"
                                size="sm"
                                disabled={!canRestoreSelected || restoring}
                                onClick={() => setConfirmOpen(true)}
                                className="shrink-0"
                            >
                                Restore Revision #{selectedRevision.number}
                            </Button>
                        </div>
                    )}
                </SheetContent>
            </Sheet>

            {/* 480px Restore Confirmation Dialog (`frame:2pbre0d4qv`, dimmed backdrop, NO blur) */}
            <AlertDialog
                open={confirmOpen}
                onOpenChange={(nextOpen) => {
                    if (!restoring) setConfirmOpen(nextOpen);
                }}
            >
                <AlertDialogContent data-testid="restore-confirm-dialog">
                    <AlertDialogHeader>
                        <div className="flex items-start gap-3.5">
                            <span
                                className="grid h-9 w-9 shrink-0 place-items-center rounded-md border border-warning-border bg-warning-soft text-draft"
                                aria-hidden="true"
                            >
                                <AlertTriangle className="h-4 w-4" strokeWidth={1.5} />
                            </span>
                            <div className="min-w-0 flex-1 space-y-1">
                                <AlertDialogTitle>
                                    Restore Revision #{selectedRevision?.number}?
                                </AlertDialogTitle>
                                <AlertDialogDescription>
                                    {changedFieldHandles.length > 0
                                        ? `${formatNaturalFieldList(changedFieldHandles)} back to Rev #${selectedRevision?.number}.`
                                        : `This entry's content goes back to Rev #${selectedRevision?.number}.`}
                                </AlertDialogDescription>
                            </div>
                        </div>
                    </AlertDialogHeader>

                    {/* Highlighted Amber Consequence Card (`frame:2pbre0d4qv`) */}
                    <div className="divide-y divide-warning-border rounded-md border border-warning-border bg-warning-soft text-xs">
                        <div className="flex items-start gap-2.5 px-3.5 py-3">
                            <Globe2
                                className="mt-0.5 h-4 w-4 shrink-0 text-draft"
                                strokeWidth={1.5}
                                aria-hidden="true"
                            />
                            <div className="space-y-0.5">
                                {isPublished ? (
                                    <>
                                        <p className="font-semibold text-ink">
                                            Goes live on {payload?.siteDomain ?? 'your site'}{' '}
                                            immediately
                                        </p>
                                        <p className="text-ink-secondary">
                                            This entry is published. It stays Published with the
                                            same publish date.
                                        </p>
                                    </>
                                ) : (
                                    <>
                                        <p className="font-semibold text-ink">
                                            Keeps {statusDisplayLabel(currentSnapshot?.status ?? 'draft')}{' '}
                                            status and publish date
                                        </p>
                                        <p className="text-ink-secondary">
                                            Restoring brings back content only and does not publish
                                            or reschedule this entry.
                                        </p>
                                    </>
                                )}
                            </div>
                        </div>

                        {autosave && (
                            <div className="flex items-start gap-2.5 px-3.5 py-3">
                                <FileClock
                                    className="mt-0.5 h-4 w-4 shrink-0 text-draft"
                                    strokeWidth={1.5}
                                    aria-hidden="true"
                                />
                                <div className="space-y-0.5">
                                    <p className="font-semibold text-ink">
                                        Replaces your auto-saved draft from{' '}
                                        {autosave.updatedRelative}
                                    </p>
                                    <p className="text-ink-secondary">
                                        That draft isn&apos;t in the snapshots.
                                    </p>
                                </div>
                            </div>
                        )}
                    </div>

                    {payload && latestRevision && (
                        <p className="text-xs text-ink-muted">
                            This adds Rev #{payload.nextRevisionNumber}, and Rev #
                            {latestRevision.number} stays in the list.
                        </p>
                    )}

                    <AlertDialogFooter>
                        <AlertDialogCancel disabled={restoring}>Cancel</AlertDialogCancel>
                        <AlertDialogAction
                            disabled={restoring}
                            onClick={(e) => {
                                e.preventDefault();
                                void handleConfirmRestore();
                            }}
                        >
                            {restoring
                                ? 'Restoring…'
                                : isPublished
                                  ? 'Restore and publish'
                                  : `Restore Revision #${selectedRevision?.number}`}
                        </AlertDialogAction>
                    </AlertDialogFooter>
                </AlertDialogContent>
            </AlertDialog>
        </>
    );
}
