/**
 * Optimistic Concurrency 409 Conflict Resolution Modal & Field-by-Field Review Drawer (`T5.3`).
 *
 * Strictly implements Paraframe `frame:5gdd8s0umz` (Entry Editor: presence, 409 conflict)
 * and `frame:o2iajxn4qe` (Entry Editor: conflict, field review) using Stoke's real
 * `shadcn/ui` primitives, `FieldDiffViewer`, and 3-layer CSS tokens (zero hardcoded hex).
 */

import * as React from 'react';
import {
    AlertTriangle,
    Check,
    CheckCircle2,
    ChevronDown,
    ChevronRight,
    Circle,
    GitCompare,
    X,
} from 'lucide-react';
import {
    buildEntryFieldDiffs,
    countFieldDiffHunks,
    FieldDiffViewer,
    valuesDeepEqual,
    type FieldDiffDescriptor,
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
import {
    Dialog,
    DialogContent,
    DialogDescription,
    DialogTitle,
} from '@/components/ui/dialog';
import { Kbd } from '@/components/ui/kbd';
import { Sheet, SheetContent, SheetDescription, SheetTitle } from '@/components/ui/sheet';
import { cn } from '@/lib/utils';
import type {
    EntryFormValues,
    HydratedRelations,
    ResolvedFieldDef,
} from '@/types/blueprint';

export interface ConflictLatestEntry {
    id: string;
    slug: string;
    status: string;
    publishedAt?: string | null;
    updatedAt: string;
    updatedRelative: string;
    updatedBy?: string | null;
    etag: string;
    data: Record<string, unknown>;
    bodyMarkdown: string;
    hydratedRelations?: HydratedRelations;
}

export interface EntryConflictState {
    expected: string;
    actual?: string | null;
    message: string;
    latest: ConflictLatestEntry;
    localValues: EntryFormValues;
}

export type FieldMergeChoice = 'mine' | 'latest';

const META_FIELD_HANDLES = new Set(['status', 'slug', 'published_at']);

/**
 * Builds the ordered list of differing fields between the editor's unsaved local values (`left`)
 * and the latest persisted version on disk (`right`), including Blueprint fields, `body_markdown`,
 * `status`, `slug`, and `published_at`.
 */
export function buildConflictFieldDiffs(
    localValues: EntryFormValues,
    latest: ConflictLatestEntry,
    blueprintFields: readonly ResolvedFieldDef[],
): FieldDiffDescriptor[] {
    const contentDiffs = buildEntryFieldDiffs({
        leftData: localValues.data ?? {},
        rightData: latest.data ?? {},
        leftBodyMarkdown: localValues.bodyMarkdown ?? '',
        rightBodyMarkdown: latest.bodyMarkdown ?? '',
        blueprintFields,
    });

    const metaDiffs: FieldDiffDescriptor[] = [];

    if (!valuesDeepEqual(localValues.slug.trim(), latest.slug.trim())) {
        metaDiffs.push({
            handle: 'slug',
            label: 'Slug',
            type: 'slug',
            leftValue: localValues.slug.trim(),
            rightValue: latest.slug.trim(),
        });
    }

    if (!valuesDeepEqual(localValues.status, latest.status)) {
        metaDiffs.push({
            handle: 'status',
            label: 'Status',
            type: 'select',
            leftValue: localValues.status,
            rightValue: latest.status,
        });
    }

    const localPub = localValues.publishedAt?.trim() || null;
    const latestPub = latest.publishedAt?.trim() || null;
    if (!valuesDeepEqual(localPub, latestPub)) {
        metaDiffs.push({
            handle: 'published_at',
            label: 'Publish date',
            type: 'date',
            leftValue: localPub,
            rightValue: latestPub,
        });
    }

    return [...contentDiffs, ...metaDiffs].filter(
        (field) => !valuesDeepEqual(field.leftValue, field.rightValue),
    );
}

/**
 * Produces merged [`EntryFormValues`] starting from `latest` on disk and applying `'mine'`
 * choices strictly for fields where the editor chose `'mine'`.
 */
export function mergeConflictValues(
    localValues: EntryFormValues,
    latest: ConflictLatestEntry,
    differingFields: readonly FieldDiffDescriptor[],
    decisions: Readonly<Record<string, FieldMergeChoice>>,
): EntryFormValues {
    const mergedData: Record<string, unknown> = { ...(latest.data ?? {}) };
    let mergedSlug = latest.slug;
    let mergedStatus = latest.status;
    let mergedPublishedAt = latest.publishedAt ?? null;
    let mergedBodyMarkdown = latest.bodyMarkdown ?? '';

    for (const field of differingFields) {
        const choice = decisions[field.handle];
        if (choice !== 'mine') {
            continue;
        }
        if (field.handle === 'slug') {
            mergedSlug = localValues.slug.trim();
        } else if (field.handle === 'status') {
            mergedStatus = localValues.status;
        } else if (field.handle === 'published_at') {
            mergedPublishedAt = localValues.publishedAt ?? null;
        } else if (field.handle === 'body_markdown') {
            mergedBodyMarkdown = localValues.bodyMarkdown ?? '';
        } else if (!META_FIELD_HANDLES.has(field.handle)) {
            mergedData[field.handle] = localValues.data?.[field.handle] ?? null;
        }
    }

    return {
        slug: mergedSlug,
        status: mergedStatus,
        publishedAt: mergedPublishedAt,
        blueprint: localValues.blueprint,
        site: localValues.site,
        originId: localValues.originId,
        data: mergedData,
        bodyMarkdown: mergedBodyMarkdown,
    };
}

function summarizeDiffPreview(field: FieldDiffDescriptor): string {
    const left = typeof field.leftValue === 'string' ? field.leftValue.trim() : '';
    const right = typeof field.rightValue === 'string' ? field.rightValue.trim() : '';
    if (left && right) {
        const shortLeft = left.length > 26 ? `${left.slice(0, 26)}…` : left;
        const shortRight = right.length > 26 ? `${right.slice(0, 26)}…` : right;
        return `“${shortLeft}” vs. “${shortRight}”`;
    }
    return 'Changed in both versions';
}

export interface ConflictResolutionModalProps {
    open: boolean;
    conflict: EntryConflictState | null;
    blueprintFields: readonly ResolvedFieldDef[];
    saving?: boolean;
    onOpenChange: (open: boolean) => void;
    /** Primary CTA: opens the field-by-field merge drawer keeping unsaved local changes. */
    onReloadAndReview: () => void;
    /** Secondary action: discards local changes and reloads the latest remote entry. */
    onReloadLatest: () => void;
    /** Opens the same field diff drawer in read-only inspection mode. */
    onViewFieldDiff: () => void;
    /** Explicit confirmed overwrite saving local values against `conflict.latest.etag`. */
    onOverwriteWithMine: () => void;
}

/**
 * Centered 560px 409 Conflict Resolution Modal (`frame:5gdd8s0umz`).
 */
export function ConflictResolutionModal({
    open,
    conflict,
    blueprintFields,
    saving = false,
    onOpenChange,
    onReloadAndReview,
    onReloadLatest,
    onViewFieldDiff,
    onOverwriteWithMine,
}: ConflictResolutionModalProps) {
    const [expandedHandle, setExpandedHandle] = React.useState<string | null>(null);
    const [overwriteConfirmOpen, setOverwriteConfirmOpen] = React.useState(false);

    const differingFields = React.useMemo(
        () =>
            conflict
                ? buildConflictFieldDiffs(conflict.localValues, conflict.latest, blueprintFields)
                : [],
        [blueprintFields, conflict],
    );

    // Default to expanding the first multi-word text field (like Summary in `frame:5gdd8s0umz`).
    React.useEffect(() => {
        if (!open || differingFields.length === 0) {
            setExpandedHandle(null);
            return;
        }
        const preferred =
            differingFields.find(
                (f) => f.type === 'textarea' || f.type === 'markdown' || f.type === 'aesop',
            ) ?? differingFields[0];
        setExpandedHandle(preferred?.handle ?? null);
    }, [open, differingFields]);

    if (!conflict) {
        return null;
    }

    const remoteAuthor = conflict.latest.updatedBy?.trim() || 'another editor';

    return (
        <>
            <Dialog open={open} onOpenChange={onOpenChange}>
                <DialogContent
                    hideCloseButton
                    data-testid="conflict-409-modal"
                    className="max-w-[560px] gap-0 overflow-hidden rounded-lg border border-border-strong bg-elevated p-0 shadow-dialog"
                >
                    {/* Header (`frame:5gdd8s0umz`) */}
                    <div className="px-6 pt-5 pb-3">
                        <div className="flex items-start gap-3">
                            <span
                                className="mt-0.5 inline-flex shrink-0 items-center justify-center text-draft"
                                aria-hidden="true"
                            >
                                <AlertTriangle className="h-[18px] w-[18px]" strokeWidth={1.75} />
                            </span>
                            <div className="min-w-0 space-y-1">
                                <DialogTitle className="text-[17px] font-semibold tracking-[-0.015em] text-ink">
                                    Entry updated elsewhere (409 Conflict)
                                </DialogTitle>
                                <DialogDescription className="font-mono text-xs text-ink-muted">
                                    Updated {conflict.latest.updatedRelative} by {remoteAuthor} · ETag
                                    mismatch
                                </DialogDescription>
                            </div>
                        </div>

                        <p className="mt-3.5 text-[13.5px] leading-relaxed text-ink-secondary">
                            {conflict.message ||
                                'Saving now would overwrite changes made since you opened this draft.'}
                        </p>
                    </div>

                    {/* Expandable Field Summary Table */}
                    <div className="px-6 pb-4">
                        <div className="overflow-hidden rounded-md border border-border bg-surface">
                            <div className="grid grid-cols-[110px_1fr_auto] items-center gap-2 border-b border-border bg-subtle/60 px-3 py-2 text-[11px] font-medium text-ink-muted">
                                <span>Field</span>
                                <span>Yours vs. on disk</span>
                                <span className="text-right">Differences</span>
                            </div>

                            {differingFields.length === 0 ? (
                                <div className="px-3 py-3 text-xs text-ink-muted">
                                    Metadata or ETag changed on disk with no field text differences.
                                </div>
                            ) : (
                                <div className="divide-y divide-border-row">
                                    {differingFields.map((field) => {
                                        const isExpanded = expandedHandle === field.handle;
                                        const hunks = countFieldDiffHunks(field);
                                        return (
                                            <div key={field.handle}>
                                                <button
                                                    type="button"
                                                    aria-expanded={isExpanded}
                                                    onClick={() =>
                                                        setExpandedHandle((prev) =>
                                                            prev === field.handle
                                                                ? null
                                                                : field.handle,
                                                        )
                                                    }
                                                    className="grid w-full grid-cols-[110px_1fr_auto] items-center gap-2 px-3 py-2.5 text-left text-[13px] transition-colors hover:bg-subtle/50 cursor-pointer"
                                                >
                                                    <span className="truncate font-medium text-ink">
                                                        {field.label ?? field.handle}
                                                    </span>
                                                    <span className="min-w-0 truncate text-xs text-ink-secondary">
                                                        {field.handle === 'status' ? (
                                                            <span className="inline-flex items-center gap-1.5">
                                                                <StatusChip
                                                                    status={String(
                                                                        field.leftValue ?? 'draft',
                                                                    )}
                                                                    size="sm"
                                                                />
                                                                <span className="text-ink-muted">
                                                                    vs.
                                                                </span>
                                                                <StatusChip
                                                                    status={String(
                                                                        field.rightValue ?? 'draft',
                                                                    )}
                                                                    size="sm"
                                                                />
                                                            </span>
                                                        ) : (
                                                            summarizeDiffPreview(field)
                                                        )}
                                                    </span>
                                                    <span className="inline-flex shrink-0 items-center gap-1.5">
                                                        <span className="rounded-sm border border-border bg-subtle px-1.5 py-0.5 font-mono text-[10.5px] text-ink-secondary tabular-nums">
                                                            {hunks}{' '}
                                                            {hunks === 1 ? 'diff' : 'diffs'}
                                                        </span>
                                                        {isExpanded ? (
                                                            <ChevronDown
                                                                className="h-3.5 w-3.5 text-ink-muted"
                                                                strokeWidth={1.75}
                                                                aria-hidden="true"
                                                            />
                                                        ) : (
                                                            <ChevronRight
                                                                className="h-3.5 w-3.5 text-ink-muted"
                                                                strokeWidth={1.75}
                                                                aria-hidden="true"
                                                            />
                                                        )}
                                                    </span>
                                                </button>

                                                {isExpanded && (
                                                    <div className="border-t border-border bg-subtle/25 p-2.5">
                                                        <FieldDiffViewer
                                                            fields={[field]}
                                                            leftLabel="Your version"
                                                            rightLabel="Latest on disk"
                                                            viewMode="side-by-side"
                                                            tone="conflict"
                                                            hideSummaryBar
                                                            hideLineNumbers
                                                            renderSideValue={(f, _side, value) =>
                                                                f.handle === 'status' ? (
                                                                    <StatusChip
                                                                        status={String(
                                                                            value ?? 'draft',
                                                                        )}
                                                                        size="sm"
                                                                    />
                                                                ) : undefined
                                                            }
                                                        />
                                                    </div>
                                                )}
                                            </div>
                                        );
                                    })}
                                </div>
                            )}
                        </div>
                    </div>

                    {/* Footer Actions (`frame:5gdd8s0umz`) */}
                    <div className="space-y-3 border-t border-border bg-surface px-6 py-4">
                        <div className="flex items-center justify-between gap-2 text-xs">
                            <button
                                type="button"
                                onClick={onViewFieldDiff}
                                className="inline-flex items-center gap-1.5 font-medium text-ink-secondary transition-colors hover:text-ink cursor-pointer"
                            >
                                <GitCompare className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />
                                <span>View Field Diff</span>
                            </button>
                            <span className="text-ink-muted">
                                Nothing is lost until you pick one.
                            </span>
                        </div>

                        <div className="flex flex-wrap items-center justify-between gap-2">
                            <Button
                                type="button"
                                variant="secondary"
                                size="sm"
                                disabled={saving}
                                onClick={onReloadLatest}
                            >
                                Reload Latest
                            </Button>

                            <Button
                                type="button"
                                variant="outline"
                                size="sm"
                                disabled={saving}
                                onClick={() => setOverwriteConfirmOpen(true)}
                                className="border-danger-border text-danger hover:bg-danger-soft hover:text-danger"
                            >
                                Overwrite with My Version
                            </Button>

                            <Button
                                type="button"
                                size="sm"
                                disabled={saving}
                                onClick={onReloadAndReview}
                            >
                                Reload &amp; Review
                            </Button>
                        </div>
                    </div>
                </DialogContent>
            </Dialog>

            {/* Explicit Confirmation Dialog for Destructive Overwrite (480px, no blur) */}
            <AlertDialog open={overwriteConfirmOpen} onOpenChange={setOverwriteConfirmOpen}>
                <AlertDialogContent data-testid="conflict-overwrite-confirm">
                    <AlertDialogHeader>
                        <div className="flex items-start gap-3.5">
                            <span
                                className="grid h-9 w-9 shrink-0 place-items-center rounded-md border border-danger-border bg-danger-soft text-danger"
                                aria-hidden="true"
                            >
                                <AlertTriangle className="h-4 w-4" strokeWidth={1.75} />
                            </span>
                            <div className="space-y-1.5">
                                <AlertDialogTitle>Overwrite latest version on disk?</AlertDialogTitle>
                                <AlertDialogDescription>
                                    This saves your version over changes saved{' '}
                                    {conflict.latest.updatedRelative} by {remoteAuthor}. The
                                    previous version stays in Revisions history, but the current
                                    file on disk will be replaced.
                                </AlertDialogDescription>
                            </div>
                        </div>
                    </AlertDialogHeader>
                    <AlertDialogFooter>
                        <AlertDialogCancel disabled={saving}>Cancel</AlertDialogCancel>
                        <AlertDialogAction
                            variant="destructive"
                            disabled={saving}
                            onClick={(e) => {
                                e.preventDefault();
                                setOverwriteConfirmOpen(false);
                                onOverwriteWithMine();
                            }}
                        >
                            {saving ? 'Saving…' : 'Confirm Overwrite'}
                        </AlertDialogAction>
                    </AlertDialogFooter>
                </AlertDialogContent>
            </AlertDialog>
        </>
    );
}

export interface ConflictFieldReviewDrawerProps {
    open: boolean;
    readOnly?: boolean;
    conflict: EntryConflictState | null;
    blueprintFields: readonly ResolvedFieldDef[];
    saving?: boolean;
    onOpenChange: (open: boolean) => void;
    onSwitchToResolve?: () => void;
    /** Submits the merged entry values against `conflict.latest.etag`. */
    onSaveMerged: (mergedValues: EntryFormValues, targetEtag: string) => void;
}

/**
 * 680px Right-Edge Conflict Field Review Drawer (`frame:o2iajxn4qe`).
 *
 * Reuses `FieldDiffViewer` with neutral conflict highlights:
 * - Each differing field requires an explicit **Keep mine** or **Use latest** decision.
 * - Nothing is saved until every differing field has a choice.
 * - **Save merged version** submits the merged payload against the latest ETag.
 * - Also supports `readOnly` mode when opened via **View Field Diff**.
 */
export function ConflictFieldReviewDrawer({
    open,
    readOnly = false,
    conflict,
    blueprintFields,
    saving = false,
    onOpenChange,
    onSwitchToResolve,
    onSaveMerged,
}: ConflictFieldReviewDrawerProps) {
    const [decisions, setDecisions] = React.useState<Record<string, FieldMergeChoice>>({});

    const differingFields = React.useMemo(
        () =>
            conflict
                ? buildConflictFieldDiffs(conflict.localValues, conflict.latest, blueprintFields)
                : [],
        [blueprintFields, conflict],
    );

    // Reset per-field decisions whenever a new conflict revision arrives.
    const conflictSig = conflict ? `${conflict.expected}:${conflict.latest.etag}` : '';
    React.useEffect(() => {
        setDecisions({});
    }, [conflictSig]);

    if (!conflict) {
        return null;
    }

    const totalCount = differingFields.length;
    const decidedCount = differingFields.filter((f) => Boolean(decisions[f.handle])).length;
    const undecidedFields = differingFields.filter((f) => !decisions[f.handle]);
    const remainingCount = undecidedFields.length;
    const firstUndecided = undecidedFields[0];
    const canSave = !readOnly && remainingCount === 0 && !saving;

    const selectedSides: Record<string, 'left' | 'right' | null> = {};
    for (const field of differingFields) {
        const choice = decisions[field.handle];
        selectedSides[field.handle] =
            choice === 'mine' ? 'left' : choice === 'latest' ? 'right' : null;
    }

    const applyForRemaining = (choice: FieldMergeChoice) => {
        setDecisions((prev) => {
            const next = { ...prev };
            for (const field of differingFields) {
                if (!next[field.handle]) {
                    next[field.handle] = choice;
                }
            }
            return next;
        });
    };

    const handleSaveMerged = () => {
        if (!canSave) return;
        const merged = mergeConflictValues(
            conflict.localValues,
            conflict.latest,
            differingFields,
            decisions,
        );
        onSaveMerged(merged, conflict.latest.etag);
    };

    const remoteAuthor = conflict.latest.updatedBy?.trim() || 'Another editor';

    return (
        <Sheet open={open} onOpenChange={onOpenChange}>
            <SheetContent
                side="right"
                hideCloseButton
                data-testid="conflict-field-review-drawer"
                data-readonly={readOnly ? 'true' : 'false'}
                className="w-full max-w-[680px] rounded-l-lg p-0"
            >
                <SheetTitle className="sr-only">Review changes</SheetTitle>
                <SheetDescription className="sr-only">
                    Compare your unsaved changes against the latest version on disk and choose
                    which version to keep for each differing field.
                </SheetDescription>

                {/* 56px Drawer Header (`frame:o2iajxn4qe`) */}
                <div className="flex h-14 shrink-0 items-center justify-between gap-3 border-b border-border bg-surface px-4">
                    <div className="flex min-w-0 items-center gap-2">
                        <GitCompare
                            className="h-4 w-4 shrink-0 text-ink-secondary"
                            strokeWidth={1.75}
                            aria-hidden="true"
                        />
                        <h2 className="shrink-0 text-[15px] font-semibold text-ink">
                            Review changes
                        </h2>
                        <span className="truncate text-xs text-ink-muted">
                            {remoteAuthor}&apos;s version, saved {conflict.latest.updatedRelative},
                            against yours
                        </span>
                    </div>

                    <div className="flex shrink-0 items-center gap-1.5">
                        <button
                            type="button"
                            aria-label="Close review changes"
                            onClick={() => onOpenChange(false)}
                            className="inline-flex h-8 w-8 items-center justify-center rounded-md text-ink-secondary transition-colors hover:bg-subtle hover:text-ink cursor-pointer"
                        >
                            <X className="h-4 w-4" strokeWidth={1.75} aria-hidden="true" />
                        </button>
                        <Kbd>Esc</Kbd>
                    </div>
                </div>

                {/* Progress + Neutral Legend Bar (`frame:o2iajxn4qe`) */}
                <div className="flex shrink-0 flex-wrap items-center justify-between gap-2 border-b border-border bg-surface px-4 py-2.5 text-xs">
                    {readOnly ? (
                        <div className="flex items-center gap-2.5">
                            <span className="font-medium text-ink tabular-nums">
                                {totalCount} {totalCount === 1 ? 'field differs' : 'fields differ'}{' '}
                                · Read-only diff
                            </span>
                            {onSwitchToResolve && (
                                <button
                                    type="button"
                                    onClick={onSwitchToResolve}
                                    className="font-medium text-ink underline decoration-signal-strong underline-offset-2 transition-colors hover:decoration-signal cursor-pointer"
                                >
                                    Resolve field by field
                                </button>
                            )}
                        </div>
                    ) : (
                        <div className="flex items-center gap-2.5">
                            <span
                                data-testid="conflict-decision-progress"
                                className="font-medium text-ink tabular-nums"
                            >
                                {decidedCount} of {totalCount} decided
                            </span>
                            <div className="flex items-center gap-1" aria-hidden="true">
                                {differingFields.map((field) => (
                                    <span
                                        key={field.handle}
                                        className={cn(
                                            'h-1 w-6 rounded-full transition-colors',
                                            decisions[field.handle]
                                                ? 'bg-ink'
                                                : 'bg-border-strong',
                                        )}
                                    />
                                ))}
                            </div>
                        </div>
                    )}

                    <div className="flex items-center gap-3">
                        <span className="border-b-2 border-signal-strong pb-[1px] text-[11px] font-medium text-ink">
                            Only in yours
                        </span>
                        <span className="border-b-2 border-dashed border-ink-secondary pb-[1px] text-[11px] font-medium text-ink">
                            Only in latest
                        </span>
                    </div>
                </div>

                {/* Scrollable Full-Width Field Cards (`FieldDiffViewer`) */}
                <div className="flex-1 overflow-y-auto bg-canvas p-4">
                    <FieldDiffViewer
                        fields={differingFields}
                        leftLabel="Your version"
                        rightLabel="Latest on disk"
                        viewMode="side-by-side"
                        tone="conflict"
                        hideSummaryBar
                        hideLineNumbers
                        selectedSides={readOnly ? undefined : selectedSides}
                        emptyMessage="No fields differ between your changes and the latest file on disk."
                        renderSideValue={(field, _side, value) =>
                            field.handle === 'status' ? (
                                <span className="inline-flex">
                                    <StatusChip status={String(value ?? 'draft')} size="sm" />
                                </span>
                            ) : undefined
                        }
                        renderFieldAction={(field) => {
                            if (readOnly) {
                                return null;
                            }
                            const choice = decisions[field.handle];
                            if (choice === 'mine') {
                                return (
                                    <span className="inline-flex items-center gap-1 text-xs font-medium text-ink">
                                        <Check className="h-3 w-3" strokeWidth={2} aria-hidden="true" />
                                        <span>Keeping yours</span>
                                    </span>
                                );
                            }
                            if (choice === 'latest') {
                                return (
                                    <span className="inline-flex items-center gap-1 text-xs font-medium text-ink">
                                        <Check className="h-3 w-3" strokeWidth={2} aria-hidden="true" />
                                        <span>Using latest</span>
                                    </span>
                                );
                            }
                            return (
                                <span className="inline-flex items-center gap-1.5 text-xs font-medium text-ink-secondary">
                                    <span
                                        className="h-1.5 w-1.5 rounded-full bg-signal"
                                        aria-hidden="true"
                                    />
                                    <span>Not chosen yet</span>
                                </span>
                            );
                        }}
                        renderFieldFooter={(field) => {
                            if (readOnly) {
                                return null;
                            }
                            const choice = decisions[field.handle];
                            const fieldLabel = field.label ?? field.handle;
                            return (
                                <div
                                    role="radiogroup"
                                    aria-label={`Choose version for ${fieldLabel}`}
                                    className="grid grid-cols-2 divide-x divide-border border-t border-border bg-surface"
                                >
                                    <div className="p-2.5">
                                        <button
                                            type="button"
                                            role="radio"
                                            aria-checked={choice === 'mine'}
                                            data-testid={`choose-mine-${field.handle}`}
                                            onClick={() =>
                                                setDecisions((prev) => ({
                                                    ...prev,
                                                    [field.handle]: 'mine',
                                                }))
                                            }
                                            className={cn(
                                                'flex h-9 w-full items-center gap-2 rounded-md border px-3 text-[13px] transition-colors cursor-pointer',
                                                choice === 'mine'
                                                    ? 'border-ink bg-surface font-semibold text-ink shadow-sm'
                                                    : 'border-border bg-surface font-medium text-ink-secondary hover:border-border-strong hover:text-ink',
                                            )}
                                        >
                                            {choice === 'mine' ? (
                                                <CheckCircle2
                                                    className="h-4 w-4 shrink-0 fill-ink text-surface"
                                                    strokeWidth={2}
                                                    aria-hidden="true"
                                                />
                                            ) : (
                                                <Circle
                                                    className="h-4 w-4 shrink-0 text-ink-muted"
                                                    strokeWidth={1.5}
                                                    aria-hidden="true"
                                                />
                                            )}
                                            <span>Keep mine</span>
                                        </button>
                                    </div>
                                    <div className="p-2.5">
                                        <button
                                            type="button"
                                            role="radio"
                                            aria-checked={choice === 'latest'}
                                            data-testid={`choose-latest-${field.handle}`}
                                            onClick={() =>
                                                setDecisions((prev) => ({
                                                    ...prev,
                                                    [field.handle]: 'latest',
                                                }))
                                            }
                                            className={cn(
                                                'flex h-9 w-full items-center gap-2 rounded-md border px-3 text-[13px] transition-colors cursor-pointer',
                                                choice === 'latest'
                                                    ? 'border-ink bg-surface font-semibold text-ink shadow-sm'
                                                    : 'border-border bg-surface font-medium text-ink-secondary hover:border-border-strong hover:text-ink',
                                            )}
                                        >
                                            {choice === 'latest' ? (
                                                <CheckCircle2
                                                    className="h-4 w-4 shrink-0 fill-ink text-surface"
                                                    strokeWidth={2}
                                                    aria-hidden="true"
                                                />
                                            ) : (
                                                <Circle
                                                    className="h-4 w-4 shrink-0 text-ink-muted"
                                                    strokeWidth={1.5}
                                                    aria-hidden="true"
                                                />
                                            )}
                                            <span>Use latest</span>
                                        </button>
                                    </div>
                                </div>
                            );
                        }}
                    />

                    {differingFields.length > 0 && (
                        <p className="mt-4 text-xs text-ink-muted">
                            All other fields are the same in both versions.
                        </p>
                    )}
                </div>

                {/* Footer (`frame:o2iajxn4qe`) */}
                {readOnly ? (
                    <div className="flex shrink-0 items-center justify-between gap-3 border-t border-border bg-surface px-4 py-3.5">
                        <span className="text-xs text-ink-muted">
                            Viewing read-only differences against latest on disk.
                        </span>
                        <div className="flex items-center gap-2">
                            <Button
                                type="button"
                                variant="secondary"
                                size="sm"
                                onClick={() => onOpenChange(false)}
                            >
                                Close
                            </Button>
                            {onSwitchToResolve && (
                                <Button type="button" size="sm" onClick={onSwitchToResolve}>
                                    Reload &amp; Review
                                </Button>
                            )}
                        </div>
                    </div>
                ) : (
                    <div className="shrink-0 bg-surface">
                        {remainingCount > 0 && (
                            <div className="flex items-center justify-between gap-2 border-t border-border bg-subtle/40 px-4 py-2.5 text-xs">
                                <span className="text-ink-secondary">
                                    For everything left ({remainingCount}{' '}
                                    {remainingCount === 1 ? 'field' : 'fields'})
                                </span>
                                <div className="flex items-center gap-2">
                                    <Button
                                        type="button"
                                        variant="secondary"
                                        size="sm"
                                        onClick={() => applyForRemaining('mine')}
                                    >
                                        Keep mine
                                    </Button>
                                    <Button
                                        type="button"
                                        variant="secondary"
                                        size="sm"
                                        onClick={() => applyForRemaining('latest')}
                                    >
                                        Use latest
                                    </Button>
                                </div>
                            </div>
                        )}

                        <div className="flex items-center justify-between gap-3 border-t border-border px-4 py-3.5">
                            <div className="min-w-0 leading-snug">
                                <div className="truncate text-[13px] font-medium text-ink">
                                    {remainingCount > 0 && firstUndecided
                                        ? `Choose a version for ${firstUndecided.label ?? firstUndecided.handle} to save`
                                        : 'Ready to save merged version'}
                                </div>
                                <div className="text-xs text-ink-muted">
                                    Nothing is saved until you finish.
                                </div>
                            </div>
                            <Button
                                type="button"
                                size="sm"
                                disabled={!canSave}
                                onClick={handleSaveMerged}
                            >
                                {saving ? 'Saving…' : 'Save merged version'}
                            </Button>
                        </div>
                    </div>
                )}
            </SheetContent>
        </Sheet>
    );
}
