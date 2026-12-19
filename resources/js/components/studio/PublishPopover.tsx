/**
 * Ghost-Inspired Publishing Popover, Assigned Reviewer Action Bar & Meta Inspector Review Card (`T5.4`).
 *
 * Strictly implements all four Paraframe T5.4 frames using Stoke's real `shadcn/ui` primitives
 * and 3-layer CSS tokens (zero hardcoded hex literals; In Review = amber + Eye, Scheduled = indigo +
 * Clock, primary CTAs = Ink/Bone, Violet strictly reserved for AI/MCP):
 * - `frame:bplwonqujf` — Publish popover, Schedule for later selected
 * - `frame:qiawk7eah0` — Publish popover, Submit for editorial review selected (reviewer picker + note)
 * - `frame:u23ae2d2bi` — Publish popover on a Scheduled entry (Change schedule + Revert to draft)
 * - `frame:gsalcuvja8` — Assigned reviewer top bar (Request changes popover + Approve & publish) & Meta Inspector review card
 */

import * as React from 'react';
import {
    Calendar,
    Check,
    CheckCircle2,
    ChevronDown,
    ChevronRight,
    CircleDashed,
    Clock,
    Eye,
    GitCompare,
    MessageSquare,
    Plus,
} from 'lucide-react';
import { StatusChip } from '@/components/studio/StatusChip';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Kbd } from '@/components/ui/kbd';
import { Label } from '@/components/ui/label';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import {
    Select,
    SelectContent,
    SelectItem,
    SelectTrigger,
    SelectValue,
} from '@/components/ui/select';
import { Textarea } from '@/components/ui/textarea';
import { cn } from '@/lib/utils';
import type {
    EditorialReviewSummary,
    EntryScheduleInfo,
    ReviewerOption,
} from '@/types/blueprint';

export type PublishActionMode = 'publish' | 'schedule' | 'review' | 'draft';

export interface PublishPopoverProps {
    status: string;
    siteDomain: string;
    canPublish: boolean;
    canEdit: boolean;
    busy?: boolean;
    disabled?: boolean;
    /** Currently active schedule metadata (populated when entry is `scheduled`). */
    activeSchedule?: EntryScheduleInfo | null;
    /** Candidate reviewers with publish/approval permissions for this collection. */
    reviewers?: readonly ReviewerOption[];
    /** Controlled open state (optional; defaults to internal state). */
    open?: boolean;
    onOpenChange?: (open: boolean) => void;
    /** Optional initial selected option when opened (helpful for tests & shortcuts). */
    defaultAction?: PublishActionMode;
    /** Called when clicking the primary half of the split button or confirming "Publish now". */
    onPublishNow: () => void | Promise<void>;
    /** Called with an RFC 3339 UTC timestamp (`YYYY-MM-DDTHH:MM:00Z`) when scheduling/rescheduling. */
    onSchedule: (publishAtIso: string) => void | Promise<void>;
    /** Called with selected reviewer ID (or null) and optional one-line note. */
    onSubmitForReview: (params: { reviewerId: number | null; note: string }) => void | Promise<void>;
    /** Called when confirming "Keep as draft" or "Revert to draft". */
    onRevertToDraft: () => void | Promise<void>;
}

function splitUtcDateTime(iso: string | null | undefined): { date: string; time: string } {
    if (iso) {
        const parsed = new Date(iso);
        if (!Number.isNaN(parsed.getTime())) {
            const yyyy = parsed.getUTCFullYear();
            const mm = String(parsed.getUTCMonth() + 1).padStart(2, '0');
            const dd = String(parsed.getUTCDate()).padStart(2, '0');
            const hh = String(parsed.getUTCHours()).padStart(2, '0');
            const min = String(parsed.getUTCMinutes()).padStart(2, '0');
            return { date: `${yyyy}-${mm}-${dd}`, time: `${hh}:${min}` };
        }
    }
    const tomorrow = new Date(Date.now() + 24 * 60 * 60 * 1000);
    const yyyy = tomorrow.getUTCFullYear();
    const mm = String(tomorrow.getUTCMonth() + 1).padStart(2, '0');
    const dd = String(tomorrow.getUTCDate()).padStart(2, '0');
    return { date: `${yyyy}-${mm}-${dd}`, time: '09:00' };
}

function firstNameOf(fullName: string): string {
    const trimmed = fullName.trim();
    if (!trimmed) return 'author';
    return trimmed.split(/\s+/)[0] ?? trimmed;
}

/**
 * Ghost-inspired Publish Split Button + 340px Publishing Popover (`frame:bplwonqujf`,
 * `frame:qiawk7eah0`, `frame:u23ae2d2bi`).
 */
export function PublishPopover({
    status,
    siteDomain,
    canPublish,
    canEdit,
    busy = false,
    disabled = false,
    activeSchedule = null,
    reviewers = [],
    open: controlledOpen,
    onOpenChange,
    defaultAction,
    onPublishNow,
    onSchedule,
    onSubmitForReview,
    onRevertToDraft,
}: PublishPopoverProps) {
    const [uncontrolledOpen, setUncontrolledOpen] = React.useState(false);
    const open = controlledOpen ?? uncontrolledOpen;
    const setOpen = React.useCallback(
        (next: boolean) => {
            if (onOpenChange) {
                onOpenChange(next);
            } else {
                setUncontrolledOpen(next);
            }
        },
        [onOpenChange],
    );

    const isScheduled = status === 'scheduled';
    const isDraft = status === 'draft';
    const isInReview = status === 'in_review';
    const isPublished = status === 'published';

    const computeInitialAction = React.useCallback((): PublishActionMode => {
        if (defaultAction) return defaultAction;
        if (isScheduled && canPublish) return 'schedule';
        if (canPublish) return 'publish';
        return 'review';
    }, [canPublish, defaultAction, isScheduled]);

    const [selectedAction, setSelectedAction] = React.useState<PublishActionMode>(
        computeInitialAction,
    );

    const initialDt = React.useMemo(
        () => splitUtcDateTime(activeSchedule?.scheduledAt),
        [activeSchedule?.scheduledAt],
    );
    const [scheduleDate, setScheduleDate] = React.useState(initialDt.date);
    const [scheduleTime, setScheduleTime] = React.useState(initialDt.time);
    const [scheduleError, setScheduleError] = React.useState<string | null>(null);

    const [reviewerId, setReviewerId] = React.useState<string>(() =>
        reviewers[0] ? String(reviewers[0].id) : '__any__',
    );
    const [reviewNote, setReviewNote] = React.useState('');
    const [noteOpen, setNoteOpen] = React.useState(false);

    React.useEffect(() => {
        if (open) {
            setSelectedAction(computeInitialAction());
            const dt = splitUtcDateTime(activeSchedule?.scheduledAt);
            setScheduleDate(dt.date);
            setScheduleTime(dt.time);
            setScheduleError(null);
            if (reviewers.length > 0 && reviewerId === '__any__') {
                setReviewerId(String(reviewers[0].id));
            }
        }
    }, [activeSchedule?.scheduledAt, computeInitialAction, open, reviewerId, reviewers]);

    const primaryButtonLabel = canPublish ? 'Publish' : 'Save Draft';

    const handlePrimarySplitClick = () => {
        if (busy || disabled) return;
        if (canPublish) {
            void onPublishNow();
        } else {
            void onRevertToDraft();
        }
    };

    const handleConfirmAction = async () => {
        if (busy || disabled) return;
        setScheduleError(null);

        if (selectedAction === 'publish') {
            if (!canPublish) return;
            await onPublishNow();
            setOpen(false);
            return;
        }

        if (selectedAction === 'schedule') {
            if (!canPublish) return;
            if (!scheduleDate || !scheduleTime) {
                setScheduleError('Choose both a date and time in UTC.');
                return;
            }
            const iso = `${scheduleDate}T${scheduleTime}:00Z`;
            const parsed = new Date(iso);
            if (Number.isNaN(parsed.getTime())) {
                setScheduleError('Enter a valid UTC date and time.');
                return;
            }
            await onSchedule(parsed.toISOString());
            setOpen(false);
            return;
        }

        if (selectedAction === 'review') {
            const parsedReviewerId =
                reviewerId && reviewerId !== '__any__' && /^\d+$/.test(reviewerId)
                    ? Number.parseInt(reviewerId, 10)
                    : null;
            await onSubmitForReview({
                reviewerId: parsedReviewerId,
                note: reviewNote.trim(),
            });
            setReviewNote('');
            setOpen(false);
            return;
        }

        await onRevertToDraft();
        setOpen(false);
    };

    const confirmCtaLabel = (() => {
        if (busy) return 'Saving…';
        switch (selectedAction) {
            case 'publish':
                return 'Publish Now';
            case 'schedule':
                return isScheduled ? 'Update Schedule' : 'Schedule Publish';
            case 'review':
                return 'Submit for Review';
            case 'draft':
                return isDraft ? 'Keep as Draft' : 'Revert to Draft';
        }
    })();

    const draftOptionTitle = isDraft ? 'Keep as draft' : 'Revert to draft';
    const draftOptionDescription = isScheduled
        ? 'Cancels the schedule'
        : isInReview
          ? 'Withdraws from review'
          : isPublished
            ? 'Unpublishes from live site'
            : null;

    const canRevertCurrentStatus = canEdit && (!(isPublished || isScheduled) || canPublish);
    const confirmDisabled =
        busy ||
        disabled ||
        ((selectedAction === 'publish' || selectedAction === 'schedule') && !canPublish) ||
        (selectedAction === 'draft' && !canRevertCurrentStatus);

    return (
        <Popover open={open} onOpenChange={setOpen}>
            <div className="inline-flex items-stretch rounded-md shadow-sm">
                <Button
                    type="button"
                    size="sm"
                    disabled={busy || disabled}
                    onClick={handlePrimarySplitClick}
                    className="rounded-r-none border-r border-on-accent/20 px-3.5"
                >
                    {busy ? 'Saving…' : primaryButtonLabel}
                </Button>
                <PopoverTrigger asChild>
                    <Button
                        type="button"
                        size="sm"
                        disabled={busy || disabled}
                        aria-label="Publishing options"
                        aria-expanded={open}
                        data-testid="publish-popover-trigger"
                        className={cn(
                            'rounded-l-none px-2',
                            open && 'bg-accent-hover',
                        )}
                    >
                        <ChevronDown className="h-3.5 w-3.5" aria-hidden="true" />
                    </Button>
                </PopoverTrigger>
            </div>

            <PopoverContent
                align="end"
                sideOffset={8}
                data-testid="publish-popover-content"
                className="w-[340px] rounded-md border border-border bg-elevated p-0 shadow-md"
            >
                {/* Header (`frame:bplwonqujf`, `frame:u23ae2d2bi`) */}
                <div className="border-b border-border px-4 py-3">
                    <div className="flex items-center justify-between gap-2">
                        <div className="flex items-center gap-2">
                            <span className="text-sm font-semibold text-ink">Publishing</span>
                            <StatusChip status={status} variant="pill" size="sm" />
                        </div>
                        <Kbd>⌘⇧↵</Kbd>
                    </div>
                    {isScheduled && activeSchedule?.scheduledLabel && (
                        <p
                            data-testid="publish-popover-scheduled-banner"
                            className="mt-1.5 text-xs text-ink-muted"
                        >
                            Goes live {activeSchedule.scheduledLabel}
                        </p>
                    )}
                </div>

                {/* Single-Choice Option Rows */}
                <div role="radiogroup" aria-label="Publishing action" className="divide-y divide-border">
                    {/* 1. Publish now */}
                    <div
                        className={cn(
                            'px-4 py-3 transition-colors',
                            selectedAction === 'publish' ? 'bg-subtle' : 'hover:bg-subtle/60',
                            !canPublish && 'opacity-55',
                        )}
                    >
                        <button
                            type="button"
                            role="radio"
                            aria-checked={selectedAction === 'publish'}
                            disabled={!canPublish}
                            data-testid="publish-option-publish"
                            onClick={() => setSelectedAction('publish')}
                            className="flex w-full items-start gap-2.5 text-left cursor-pointer disabled:cursor-not-allowed"
                        >
                            <CheckCircle2
                                className="mt-0.5 h-4 w-4 shrink-0 text-published"
                                strokeWidth={1.75}
                                aria-hidden="true"
                            />
                            <div className="min-w-0 flex-1">
                                <div className="text-[13.5px] font-medium text-ink">
                                    Publish now
                                </div>
                                <div className="text-xs text-ink-muted">
                                    Make live immediately on {siteDomain}
                                </div>
                            </div>
                            <RadioIndicator selected={selectedAction === 'publish'} />
                        </button>
                    </div>

                    {/* 2. Schedule for later / Change schedule */}
                    <div
                        className={cn(
                            'px-4 py-3 transition-colors',
                            selectedAction === 'schedule' ? 'bg-subtle' : 'hover:bg-subtle/60',
                            !canPublish && 'opacity-55',
                        )}
                    >
                        <button
                            type="button"
                            role="radio"
                            aria-checked={selectedAction === 'schedule'}
                            disabled={!canPublish}
                            data-testid="publish-option-schedule"
                            onClick={() => setSelectedAction('schedule')}
                            className="flex w-full items-start gap-2.5 text-left cursor-pointer disabled:cursor-not-allowed"
                        >
                            <Clock
                                className="mt-0.5 h-4 w-4 shrink-0 text-scheduled"
                                strokeWidth={1.75}
                                aria-hidden="true"
                            />
                            <div className="min-w-0 flex-1">
                                <div className="text-[13.5px] font-medium text-ink">
                                    {isScheduled ? 'Change schedule' : 'Schedule for later'}
                                </div>
                                {selectedAction !== 'schedule' && (
                                    <div className="text-xs text-ink-muted">
                                        Pick a date and time
                                    </div>
                                )}
                            </div>
                            <RadioIndicator selected={selectedAction === 'schedule'} />
                        </button>

                        {selectedAction === 'schedule' && (
                            <div className="mt-2.5 space-y-2 pl-[26px]">
                                <div className="grid grid-cols-[1fr_104px] gap-2">
                                    <div className="relative">
                                        <Calendar
                                            className="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-ink-muted"
                                            strokeWidth={1.5}
                                            aria-hidden="true"
                                        />
                                        <Input
                                            type="date"
                                            aria-label="Schedule date (UTC)"
                                            value={scheduleDate}
                                            onChange={(e) => {
                                                setScheduleDate(e.target.value);
                                                setScheduleError(null);
                                            }}
                                            className="h-8 bg-surface pl-8 pr-2 font-mono text-xs tabular-nums"
                                        />
                                    </div>
                                    <div className="relative">
                                        <Clock
                                            className="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-ink-muted"
                                            strokeWidth={1.5}
                                            aria-hidden="true"
                                        />
                                        <Input
                                            type="time"
                                            aria-label="Schedule time (UTC)"
                                            value={scheduleTime}
                                            onChange={(e) => {
                                                setScheduleTime(e.target.value);
                                                setScheduleError(null);
                                            }}
                                            className="h-8 bg-surface pl-8 pr-2 font-mono text-xs tabular-nums"
                                        />
                                    </div>
                                </div>
                                <p className="text-[11.5px] text-ink-muted">
                                    UTC · publishes automatically at this time
                                </p>
                                {scheduleError && (
                                    <p role="alert" className="text-xs font-medium text-danger">
                                        {scheduleError}
                                    </p>
                                )}
                            </div>
                        )}
                    </div>

                    {/* 3. Submit for editorial review (Amber + Eye, NEVER Violet) */}
                    <div
                        className={cn(
                            'px-4 py-3 transition-colors',
                            selectedAction === 'review' ? 'bg-subtle' : 'hover:bg-subtle/60',
                        )}
                    >
                        <button
                            type="button"
                            role="radio"
                            aria-checked={selectedAction === 'review'}
                            data-testid="publish-option-review"
                            onClick={() => setSelectedAction('review')}
                            className="flex w-full items-start gap-2.5 text-left cursor-pointer"
                        >
                            <Eye
                                className="mt-0.5 h-4 w-4 shrink-0 text-review"
                                strokeWidth={1.75}
                                aria-hidden="true"
                            />
                            <div className="min-w-0 flex-1">
                                <div className="text-[13.5px] font-medium text-ink">
                                    Submit for editorial review
                                </div>
                                <div className="text-xs text-ink-muted">
                                    Assign to a reviewer before publishing
                                </div>
                            </div>
                            <RadioIndicator selected={selectedAction === 'review'} />
                        </button>

                        {selectedAction !== 'review' ? (
                            <div className="mt-1.5 pl-[26px]">
                                <button
                                    type="button"
                                    onClick={() => {
                                        setSelectedAction('review');
                                        setNoteOpen(true);
                                    }}
                                    className="inline-flex items-center gap-1 text-xs font-medium text-ink-muted transition-colors hover:text-ink cursor-pointer"
                                >
                                    <Plus className="h-3 w-3" strokeWidth={1.75} aria-hidden="true" />
                                    <span>Add a note</span>
                                </button>
                            </div>
                        ) : (
                            <div className="mt-2.5 space-y-2.5 pl-[26px]">
                                <div className="space-y-1">
                                    <Label htmlFor="publish-reviewer-select" className="text-xs text-ink-secondary">
                                        Reviewer
                                    </Label>
                                    <Select value={reviewerId} onValueChange={setReviewerId}>
                                        <SelectTrigger
                                            id="publish-reviewer-select"
                                            aria-label="Reviewer"
                                            className="h-9 bg-surface px-2.5 text-[13px]"
                                        >
                                            <SelectValue placeholder="Choose a reviewer" />
                                        </SelectTrigger>
                                        <SelectContent>
                                            {reviewers.length === 0 ? (
                                                <SelectItem value="__any__">
                                                    Any available editor
                                                </SelectItem>
                                            ) : (
                                                <>
                                                    {reviewers.map((rev) => (
                                                        <SelectItem
                                                            key={rev.id}
                                                            value={String(rev.id)}
                                                        >
                                                            <span className="inline-flex items-center gap-2">
                                                                <span className="grid h-5 w-5 shrink-0 place-items-center rounded-full border border-border bg-subtle text-[10px] font-semibold text-ink-secondary">
                                                                    {rev.initials}
                                                                </span>
                                                                <span className="font-medium text-ink">
                                                                    {rev.name}
                                                                </span>
                                                                <span className="text-xs text-ink-muted">
                                                                    {rev.role}
                                                                </span>
                                                            </span>
                                                        </SelectItem>
                                                    ))}
                                                    <SelectItem value="__any__">
                                                        Any available reviewer
                                                    </SelectItem>
                                                </>
                                            )}
                                        </SelectContent>
                                    </Select>
                                </div>

                                {noteOpen || reviewNote.length > 0 ? (
                                    <div className="space-y-1">
                                        <Label
                                            htmlFor="publish-review-note"
                                            className="text-xs text-ink-secondary"
                                        >
                                            Note{' '}
                                            <span className="font-normal text-ink-muted">
                                                (optional)
                                            </span>
                                        </Label>
                                        <Input
                                            id="publish-review-note"
                                            type="text"
                                            maxLength={500}
                                            value={reviewNote}
                                            onChange={(e) => setReviewNote(e.target.value)}
                                            placeholder="Add a one-line note for the reviewer…"
                                            className="h-9 bg-surface text-[13px]"
                                        />
                                    </div>
                                ) : (
                                    <button
                                        type="button"
                                        onClick={() => setNoteOpen(true)}
                                        className="inline-flex items-center gap-1 text-xs font-medium text-ink-muted transition-colors hover:text-ink cursor-pointer"
                                    >
                                        <Plus
                                            className="h-3 w-3"
                                            strokeWidth={1.75}
                                            aria-hidden="true"
                                        />
                                        <span>Add a note</span>
                                    </button>
                                )}
                            </div>
                        )}
                    </div>

                    {/* 4. Keep as draft / Revert to draft */}
                    <div
                        className={cn(
                            'px-4 py-3 transition-colors',
                            selectedAction === 'draft' ? 'bg-subtle' : 'hover:bg-subtle/60',
                            !canRevertCurrentStatus && 'opacity-55',
                        )}
                    >
                        <button
                            type="button"
                            role="radio"
                            aria-checked={selectedAction === 'draft'}
                            disabled={!canRevertCurrentStatus}
                            data-testid="publish-option-draft"
                            onClick={() => setSelectedAction('draft')}
                            className="flex w-full items-start gap-2.5 text-left cursor-pointer disabled:cursor-not-allowed"
                        >
                            <CircleDashed
                                className="mt-0.5 h-4 w-4 shrink-0 text-ink-secondary"
                                strokeWidth={1.75}
                                aria-hidden="true"
                            />
                            <div className="min-w-0 flex-1">
                                <div className="text-[13.5px] font-medium text-ink">
                                    {draftOptionTitle}
                                </div>
                                {draftOptionDescription && (
                                    <div className="text-xs text-ink-muted">
                                        {draftOptionDescription}
                                    </div>
                                )}
                            </div>
                            <RadioIndicator selected={selectedAction === 'draft'} />
                        </button>
                    </div>
                </div>

                {/* Footer */}
                <div className="flex items-center justify-between gap-2 border-t border-border px-4 py-3">
                    <button
                        type="button"
                        onClick={() => setOpen(false)}
                        className="text-[13px] font-medium text-ink-secondary transition-colors hover:text-ink cursor-pointer"
                    >
                        Cancel
                    </button>
                    <Button
                        type="button"
                        size="sm"
                        disabled={confirmDisabled}
                        data-testid="publish-popover-confirm"
                        onClick={() => void handleConfirmAction()}
                    >
                        {confirmCtaLabel}
                    </Button>
                </div>
            </PopoverContent>
        </Popover>
    );
}

function RadioIndicator({ selected }: { selected: boolean }) {
    return (
        <span
            aria-hidden="true"
            className={cn(
                'mt-0.5 grid h-4 w-4 shrink-0 place-items-center rounded-full border transition-colors',
                selected
                    ? 'border-signal bg-signal'
                    : 'border-border-strong bg-surface',
            )}
        >
            {selected && <span className="h-1.5 w-1.5 rounded-full bg-on-signal" />}
        </span>
    );
}

// ============================================================================
// Assigned Reviewer Top Bar Actions (`frame:gsalcuvja8`)
// ============================================================================

export interface ReviewerActionBarProps {
    review: EditorialReviewSummary;
    busy?: boolean;
    onApproveAndPublish: () => void | Promise<void>;
    onRequestChanges: (feedback: string) => void | Promise<void>;
    /** Optional controlled popover open state (for deterministic tests). */
    defaultRequestChangesOpen?: boolean;
}

/**
 * Replaces the Publish split button in `Entries/Edit.tsx` when the signed-in user is the
 * assigned reviewer (or authorized approver) for an `In Review` entry (`frame:gsalcuvja8`).
 */
export function ReviewerActionBar({
    review,
    busy = false,
    onApproveAndPublish,
    onRequestChanges,
    defaultRequestChangesOpen = false,
}: ReviewerActionBarProps) {
    const [requestOpen, setRequestOpen] = React.useState(defaultRequestChangesOpen);
    const [feedback, setFeedback] = React.useState('');
    const authorFirst = firstNameOf(review.authorName);

    const trimmedFeedback = feedback.trim();
    const canSendBack = trimmedFeedback.length > 0 && !busy;

    const handleSendBack = async () => {
        if (!canSendBack) return;
        await onRequestChanges(trimmedFeedback);
        setFeedback('');
        setRequestOpen(false);
    };

    return (
        <div
            data-testid="reviewer-action-bar"
            className="inline-flex items-center gap-2"
        >
            <Popover open={requestOpen} onOpenChange={setRequestOpen}>
                <PopoverTrigger asChild>
                    <Button
                        type="button"
                        variant="secondary"
                        size="sm"
                        disabled={busy}
                        data-testid="reviewer-request-changes-trigger"
                        className="gap-1.5"
                    >
                        <MessageSquare className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />
                        <span>Request changes</span>
                    </Button>
                </PopoverTrigger>
                <PopoverContent
                    align="end"
                    sideOffset={8}
                    data-testid="request-changes-popover"
                    className="w-[340px] rounded-md border border-border bg-elevated p-0 shadow-md"
                >
                    <div className="flex items-center justify-between gap-2 border-b border-border px-4 py-3">
                        <span className="text-sm font-semibold text-ink">Request changes</span>
                        <Kbd>Esc</Kbd>
                    </div>

                    <div className="space-y-3 p-4">
                        <div className="space-y-1.5">
                            <div className="flex items-baseline justify-between gap-2">
                                <Label htmlFor="reviewer-feedback-input" className="text-xs font-medium text-ink">
                                    Feedback for {authorFirst}
                                </Label>
                                <span className="text-[11px] text-ink-muted">Required</span>
                            </div>
                            <Textarea
                                id="reviewer-feedback-input"
                                rows={3}
                                autoFocus
                                required
                                maxLength={4000}
                                value={feedback}
                                onChange={(e) => setFeedback(e.target.value)}
                                placeholder={`Explain what ${authorFirst} should update before publishing…`}
                                className="min-h-[84px] resize-y border-border-focus bg-surface text-[13px] leading-relaxed"
                            />
                        </div>

                        <p className="flex items-center gap-1.5 text-xs text-ink-muted">
                            <CircleDashed
                                className="h-3.5 w-3.5 shrink-0 text-draft"
                                strokeWidth={1.75}
                                aria-hidden="true"
                            />
                            <span>
                                Entry goes back to Draft and {authorFirst} is notified.
                            </span>
                        </p>
                    </div>

                    <div className="flex items-center justify-between gap-2 border-t border-border px-4 py-3">
                        <button
                            type="button"
                            onClick={() => setRequestOpen(false)}
                            className="text-[13px] font-medium text-ink-secondary transition-colors hover:text-ink cursor-pointer"
                        >
                            Cancel
                        </button>
                        <Button
                            type="button"
                            size="sm"
                            disabled={!canSendBack}
                            data-testid="reviewer-send-back-confirm"
                            onClick={() => void handleSendBack()}
                        >
                            {busy ? 'Sending…' : `Send back to ${authorFirst}`}
                        </Button>
                    </div>
                </PopoverContent>
            </Popover>

            <Button
                type="button"
                size="sm"
                disabled={busy}
                data-testid="reviewer-approve-publish"
                onClick={() => void onApproveAndPublish()}
                className="gap-1.5"
            >
                <Check className="h-3.5 w-3.5" strokeWidth={2} aria-hidden="true" />
                <span>{busy ? 'Publishing…' : 'Approve & publish'}</span>
                <Kbd className="border-on-accent/25 bg-on-accent/15 text-on-accent">⌘⇧↵</Kbd>
            </Button>
        </div>
    );
}

// ============================================================================
// Meta Inspector Review Card (`frame:gsalcuvja8`)
// ============================================================================

export interface ReviewInspectorCardProps {
    review: EditorialReviewSummary;
    onViewChanges?: () => void;
}

/**
 * Compact review card rendered at the top of the Entry Meta Inspector when an entry is
 * `In Review` (`frame:gsalcuvja8`): shows who asked, when, their note, and a link to diff changes.
 */
export function ReviewInspectorCard({ review, onViewChanges }: ReviewInspectorCardProps) {
    return (
        <div
            data-testid="inspector-review-card"
            className="space-y-3 rounded-md border border-border bg-subtle/40 p-3.5"
        >
            <div className="flex items-start gap-2.5">
                <span
                    className="grid h-7 w-7 shrink-0 place-items-center rounded-full border border-border bg-surface text-[11px] font-semibold text-ink-secondary"
                    aria-hidden="true"
                >
                    {review.authorInitials}
                </span>
                <div className="min-w-0 leading-snug">
                    <div className="text-[13px] font-medium text-ink">
                        {review.authorName}{' '}
                        {review.isCurrentUserReviewer ? 'asked for your review' : 'requested review'}
                    </div>
                    <div className="text-xs text-ink-muted">{review.createdRelative}</div>
                </div>
            </div>

            {review.note && (
                <blockquote className="text-[13px] leading-relaxed text-ink-secondary">
                    &ldquo;{review.note}&rdquo;
                </blockquote>
            )}

            {onViewChanges && (
                <button
                    type="button"
                    onClick={onViewChanges}
                    className="flex w-full items-center justify-between gap-2 border-t border-border pt-2.5 text-left text-xs transition-colors hover:text-ink cursor-pointer"
                >
                    <span className="inline-flex items-center gap-1.5 font-medium text-ink">
                        <GitCompare className="h-3.5 w-3.5 text-ink-muted" strokeWidth={1.75} aria-hidden="true" />
                        <span>View changes</span>
                    </span>
                    <span className="inline-flex items-center gap-1 text-ink-muted">
                        <span>{review.sinceLabel ?? 'in history'}</span>
                        <ChevronRight className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />
                    </span>
                </button>
            )}
        </div>
    );
}
