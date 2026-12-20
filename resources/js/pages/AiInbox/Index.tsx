import * as React from 'react';
import { Head, Link, router, usePage } from '@inertiajs/react';
import {
    AlertCircle,
    Check,
    CheckCircle2,
    Columns2,
    KeyRound,
    Loader2,
    PauseCircle,
    Rows3,
    ShieldAlert,
    ShieldCheck,
    Sparkles,
    SquarePen,
    Trash2,
    XCircle,
} from 'lucide-react';
import { toast } from 'sonner';
import {
    buildEntryFieldDiffs,
    FieldDiffViewer,
    type DiffViewMode,
} from '@/components/studio/FieldDiffViewer';
import {
    AlertDialog,
    AlertDialogCancel,
    AlertDialogContent,
    AlertDialogDescription,
    AlertDialogFooter,
    AlertDialogHeader,
    AlertDialogTitle,
} from '@/components/ui/alert-dialog';
import { Button } from '@/components/ui/button';
import { StudioLayout } from '@/layouts/StudioLayout';
import { buildJsonHeaders, cpFetch } from '@/lib/csrf';
import { usePollingFallback } from '@/lib/echo';
import { cn } from '@/lib/utils';
import type { FieldType, ResolvedFieldDef } from '@/types/blueprint';
import type { SharedPageProps } from '@/types/inertia';

export interface McpActivityRowDto {
    id: number;
    toolName: string;
    rawAction: string;
    actorId: string | null;
    actorLabel: string;
    transport: string;
    transportBadge: string;
    targetPath: string | null;
    summary: string;
    outcome: string;
    statusKind: 'held' | 'passed' | 'failed';
    statusLabel: string;
    durationMs: number | null;
    createdAt: string;
    createdTimeLabel: string;
    createdDayGroup: string;
    createdRelative: string;
    linkedReviewId: number | null;
}

export interface AiDiffFieldDefDto {
    handle: string;
    display: string;
    type: string;
}

export interface AiReviewItemDto {
    id: number;
    entryId: string;
    collection: string;
    collectionTitle: string;
    site: string;
    status: string;
    entryTitle: string;
    entrySlug: string;
    entryUri: string | null;
    entryExists: boolean;
    isNewEntry: boolean;
    isAiAuthored: boolean;
    actorLabel: string;
    notes: string | null;
    feedback: string | null;
    createdAt: string;
    createdTimeLabel: string;
    createdRelative: string;
    decidedAt: string | null;
    beforeData: Record<string, unknown>;
    beforeBodyMarkdown: string;
    afterData: Record<string, unknown>;
    afterBodyMarkdown: string;
    blueprintFields: AiDiffFieldDefDto[];
    canApprove: boolean;
    canReject: boolean;
    editUrl: string;
    approveUrl: string;
    rejectUrl: string;
    policyBannerTitle: string;
    policyBannerBody: string;
}

export interface AiInboxSummaryDto {
    totalCallsToday: number;
    totalCalls: number;
    heldCount: number;
    failedCount: number;
    passedCount: number;
    draftOnlyPolicy: boolean;
    canManageTokens: boolean;
}

export interface AiInboxPayload {
    activity: McpActivityRowDto[];
    reviews: AiReviewItemDto[];
    summary: AiInboxSummaryDto;
    tokensUrl: string;
}

type AiInboxPageProps = SharedPageProps & AiInboxPayload;
type ActivityFilter = 'all' | 'held' | 'failed';

interface BacklinkWarningItem {
    entryId: string;
    title: string;
    collection: string;
}

/**
 * Control Panel AI / MCP Activity Log & Draft Approval Inbox (`T5.7`, Paraframe `frame:1f1inwko08`).
 *
 * Subscribes to `private-cp.ai.inbox` live props via Laravel Reverb (`McpActionLogged` and
 * `EditorialReviewUpdated`), gracefully degrading to 4-second HTTP polling when Reverb is off.
 */
export default function AiInboxPage() {
    const props = usePage<AiInboxPageProps>().props;
    const activity = props.activity ?? [];
    const reviews = props.reviews ?? [];
    const summary = props.summary ?? {
        totalCallsToday: 0,
        totalCalls: 0,
        heldCount: 0,
        failedCount: 0,
        passedCount: 0,
        draftOnlyPolicy: false,
        canManageTokens: false,
    };
    const tokensUrl = props.tokensUrl || `${props.brand?.cpPrefix || '/cp'}/settings/tokens`;

    const [filter, setFilter] = React.useState<ActivityFilter>('all');
    const [diffViewMode, setDiffViewMode] = React.useState<DiffViewMode>('side-by-side');

    const pendingReviews = React.useMemo(
        () => reviews.filter((r) => r.status === 'in_review'),
        [reviews],
    );

    const [selectedReviewId, setSelectedReviewId] = React.useState<number | null>(
        () => pendingReviews[0]?.id ?? null,
    );

    // Keep selected review synced when items are approved/rejected or new drafts stream in.
    React.useEffect(() => {
        setSelectedReviewId((prev) => {
            if (prev !== null && reviews.some((r) => r.id === prev)) {
                return prev;
            }
            return pendingReviews[0]?.id ?? null;
        });
    }, [pendingReviews, reviews]);

    // Graceful HTTP polling fallback whenever Reverb WebSockets are disabled or offline.
    const { status: realtimeStatus, isPolling } = usePollingFallback(() => {
        router.reload({ only: ['activity', 'reviews', 'summary', 'aiPendingCount'] });
    }, 4000);

    const [approvingId, setApprovingId] = React.useState<number | null>(null);
    const [rejectDialogOpen, setRejectDialogOpen] = React.useState(false);
    const [rejectReason, setRejectReason] = React.useState('');
    const [rejecting, setRejecting] = React.useState(false);
    const [rejectBacklinks, setRejectBacklinks] = React.useState<BacklinkWarningItem[] | null>(
        null,
    );
    const [actionError, setActionError] = React.useState<string | null>(null);

    const selectedReview = React.useMemo(
        () => reviews.find((r) => r.id === selectedReviewId) ?? pendingReviews[0] ?? null,
        [pendingReviews, reviews, selectedReviewId],
    );

    const filteredActivity = React.useMemo(() => {
        if (filter === 'held') {
            return activity.filter((item) => item.statusKind === 'held');
        }
        if (filter === 'failed') {
            return activity.filter((item) => item.statusKind === 'failed');
        }
        return activity;
    }, [activity, filter]);

    const groupedActivity = React.useMemo(() => {
        const groups: Array<{ day: string; items: McpActivityRowDto[] }> = [];
        for (const row of filteredActivity) {
            const last = groups[groups.length - 1];
            if (last && last.day === row.createdDayGroup) {
                last.items.push(row);
            } else {
                groups.push({ day: row.createdDayGroup, items: [row] });
            }
        }
        return groups;
    }, [filteredActivity]);

    const diffDescriptors = React.useMemo(() => {
        if (!selectedReview) return [];
        const resolvedFields: ResolvedFieldDef[] = selectedReview.blueprintFields.map((f) => ({
            handle: f.handle,
            display: f.display,
            type: f.type as FieldType,
            required: false,
            config: {},
        }));
        return buildEntryFieldDiffs({
            leftData: selectedReview.beforeData ?? {},
            rightData: selectedReview.afterData ?? {},
            leftBodyMarkdown: selectedReview.beforeBodyMarkdown,
            rightBodyMarkdown: selectedReview.afterBodyMarkdown,
            blueprintFields: resolvedFields,
        });
    }, [selectedReview]);

    const handleApprove = async (review: AiReviewItemDto) => {
        if (approvingId !== null || !review.canApprove) return;
        setApprovingId(review.id);
        setActionError(null);
        try {
            const resp = await cpFetch(review.approveUrl, {
                method: 'POST',
                credentials: 'same-origin',
                headers: buildJsonHeaders(),
                body: JSON.stringify({}),
            });
            const body = (await resp.json().catch(() => ({}))) as {
                ok?: boolean;
                message?: string;
            };
            if (!resp.ok || !body.ok) {
                const msg = body.message || `Approval failed (HTTP ${resp.status}).`;
                setActionError(msg);
                toast.error(msg);
                return;
            }
            toast.success(body.message || `Approved and published "${review.entryTitle}".`);
            router.reload({ only: ['activity', 'reviews', 'summary', 'aiPendingCount'] });
        } catch {
            const msg = 'Network error while approving draft.';
            setActionError(msg);
            toast.error(msg);
        } finally {
            setApprovingId(null);
        }
    };

    const handleRejectConfirm = async (force: boolean = false) => {
        if (!selectedReview || rejecting) return;
        setRejecting(true);
        setActionError(null);
        try {
            const resp = await cpFetch(selectedReview.rejectUrl, {
                method: 'POST',
                credentials: 'same-origin',
                headers: buildJsonHeaders(),
                body: JSON.stringify({
                    reason: rejectReason.trim() || null,
                    force,
                }),
            });
            const body = (await resp.json().catch(() => ({}))) as {
                ok?: boolean;
                error?: string;
                message?: string;
                backlinks?: BacklinkWarningItem[];
            };
            if (resp.status === 409 && body.error === 'backlinks_exist' && body.backlinks) {
                setRejectBacklinks(body.backlinks);
                toast.error(body.message || 'Other entries link to this draft.');
                return;
            }
            if (!resp.ok || !body.ok) {
                const msg = body.message || `Rejection failed (HTTP ${resp.status}).`;
                setActionError(msg);
                toast.error(msg);
                return;
            }
            toast.success(body.message || `Rejected "${selectedReview.entryTitle}".`);
            setRejectDialogOpen(false);
            setRejectReason('');
            setRejectBacklinks(null);
            router.reload({ only: ['activity', 'reviews', 'summary', 'aiPendingCount'] });
        } catch {
            const msg = 'Network error while rejecting draft.';
            setActionError(msg);
            toast.error(msg);
        } finally {
            setRejecting(false);
        }
    };

    const connectionIndicator = React.useMemo(() => {
        if (realtimeStatus === 'connected') {
            return {
                label: 'Reverb Live',
                dotClass: 'bg-published',
                pillClass: 'border-published/30 bg-published-soft text-published',
                testId: 'reverb-status-live',
            };
        }
        if (realtimeStatus === 'connecting' || realtimeStatus === 'reconnecting') {
            return {
                label: 'Reconnecting…',
                dotClass: 'bg-draft animate-pulse',
                pillClass: 'border-warning-border bg-warning-soft text-draft',
                testId: 'reverb-status-reconnecting',
            };
        }
        return {
            label: isPolling ? 'Polling fallback' : 'Offline',
            dotClass: 'bg-ink-muted',
            pillClass: 'border-border bg-subtle text-ink-secondary',
            testId: 'reverb-status-polling',
        };
    }, [isPolling, realtimeStatus]);

    return (
        <>
            <Head title="AI / MCP Inbox" />

            <StudioLayout
                activeSection="ai-inbox"
                breadcrumbs={[{ label: 'System' }, { label: 'AI / MCP Inbox' }]}
            >
                <div className="mx-auto max-w-[1320px] space-y-5">
                    {/* Page Header (`frame:1f1inwko08`) */}
                    <header className="flex flex-wrap items-end justify-between gap-4">
                        <div className="space-y-1">
                            <div className="text-[11px] font-medium uppercase tracking-[0.08em] text-ink-muted">
                                System · Agent Activity
                            </div>
                            <div className="flex flex-wrap items-center gap-3">
                                <h1 className="text-[24px] font-semibold tracking-[-0.02em] text-ink leading-tight">
                                    AI / MCP Inbox
                                </h1>
                                <span
                                    data-testid={connectionIndicator.testId}
                                    className={cn(
                                        'inline-flex items-center gap-1.5 rounded-full border px-2.5 py-0.5 text-[11.5px] font-medium',
                                        connectionIndicator.pillClass,
                                    )}
                                >
                                    <span
                                        className={cn(
                                            'h-1.5 w-1.5 rounded-full',
                                            connectionIndicator.dotClass,
                                        )}
                                        aria-hidden="true"
                                    />
                                    <span>{connectionIndicator.label}</span>
                                </span>
                            </div>
                        </div>

                        <div className="flex flex-wrap items-center gap-3">
                            <span
                                className={cn(
                                    'inline-flex items-center gap-1.5 text-[12.5px] font-medium',
                                    summary.draftOnlyPolicy
                                        ? 'text-ink-secondary'
                                        : 'text-ink-muted',
                                )}
                                data-testid="inbox-policy-badge"
                            >
                                <ShieldCheck
                                    className={cn(
                                        'h-4 w-4',
                                        summary.draftOnlyPolicy ? 'text-ai' : 'text-ink-muted',
                                    )}
                                    strokeWidth={1.75}
                                />
                                <span>
                                    {summary.draftOnlyPolicy
                                        ? 'Draft-only policy'
                                        : 'Direct publish allowed'}
                                </span>
                            </span>

                            {summary.canManageTokens && (
                                <Button
                                    asChild
                                    variant="outline"
                                    size="sm"
                                    className="h-9 gap-1.5 px-3 text-[13px]"
                                >
                                    <Link href={tokensUrl}>
                                        <KeyRound className="h-3.5 w-3.5" strokeWidth={1.75} />
                                        <span>Manage tokens</span>
                                    </Link>
                                </Button>
                            )}
                        </div>
                    </header>

                    {/* Main Split Grid (`frame:1f1inwko08`) */}
                    <div className="grid items-start gap-5 lg:grid-cols-[minmax(330px,420px)_minmax(0,1fr)]">
                        {/* Left Column: Real-Time MCP Activity Timeline + Pending Queue */}
                        <section
                            className="overflow-hidden rounded-xl border border-border bg-surface"
                            aria-label="MCP activity timeline"
                        >
                            <div className="flex flex-wrap items-center justify-between gap-2 border-b border-border px-4 py-3">
                                <div className="flex items-baseline gap-2">
                                    <h2 className="text-[13.5px] font-semibold text-ink">
                                        MCP activity
                                    </h2>
                                    <span className="text-[12px] text-ink-muted tabular-nums">
                                        {summary.totalCallsToday}{' '}
                                        {summary.totalCallsToday === 1 ? 'call' : 'calls'} today
                                    </span>
                                </div>

                                <div
                                    role="group"
                                    aria-label="Filter MCP activity"
                                    className="inline-flex items-center rounded-md border border-border bg-subtle p-0.5 text-[11.5px]"
                                >
                                    {(
                                        [
                                            { key: 'all', label: 'All' },
                                            {
                                                key: 'held',
                                                label: 'Held',
                                                count: summary.heldCount,
                                            },
                                            {
                                                key: 'failed',
                                                label: 'Failed',
                                                count:
                                                    summary.failedCount > 0
                                                        ? summary.failedCount
                                                        : undefined,
                                            },
                                        ] as const
                                    ).map((tab) => {
                                        const active = filter === tab.key;
                                        return (
                                            <button
                                                key={tab.key}
                                                type="button"
                                                onClick={() => setFilter(tab.key)}
                                                aria-pressed={active}
                                                className={cn(
                                                    'inline-flex items-center gap-1 rounded-[4px] px-2 py-0.5 font-medium transition-colors cursor-pointer',
                                                    active
                                                        ? 'bg-surface text-ink shadow-xs'
                                                        : 'text-ink-muted hover:text-ink',
                                                )}
                                            >
                                                <span>{tab.label}</span>
                                                {'count' in tab &&
                                                    typeof tab.count === 'number' &&
                                                    tab.count > 0 && (
                                                        <span
                                                            className={cn(
                                                                'tabular-nums',
                                                                tab.key === 'held'
                                                                    ? 'text-ai'
                                                                    : 'text-danger',
                                                            )}
                                                        >
                                                            {tab.count}
                                                        </span>
                                                    )}
                                            </button>
                                        );
                                    })}
                                </div>
                            </div>

                            {/* Pending Draft Queue Selector (ensures every held review is selectable even before/beyond timeline rows) */}
                            {pendingReviews.length > 0 && (
                                <div className="border-b border-border bg-subtle/35 px-4 py-2.5">
                                    <div className="mb-1.5 flex items-center justify-between text-[10.5px] font-semibold uppercase tracking-[0.06em] text-ink-muted">
                                        <span>Pending approval queue</span>
                                        <span className="tabular-nums text-ai">
                                            {pendingReviews.length} held
                                        </span>
                                    </div>
                                    <ul className="space-y-1" data-testid="pending-reviews-queue">
                                        {pendingReviews.map((rev) => {
                                            const isSelected = selectedReview?.id === rev.id;
                                            return (
                                                <li key={rev.id}>
                                                    <button
                                                        type="button"
                                                        onClick={() => {
                                                            setSelectedReviewId(rev.id);
                                                            setActionError(null);
                                                        }}
                                                        className={cn(
                                                            'relative flex w-full items-center justify-between gap-2 rounded-md border px-2.5 py-1.5 text-left text-[12.5px] transition-colors cursor-pointer',
                                                            isSelected
                                                                ? 'border-ai-border bg-ai-soft text-ink font-medium'
                                                                : 'border-transparent bg-surface text-ink-secondary hover:border-border hover:text-ink',
                                                        )}
                                                    >
                                                        <span className="flex min-w-0 items-center gap-2">
                                                            <Sparkles className="h-3.5 w-3.5 shrink-0 text-ai" />
                                                            <span className="truncate">
                                                                {rev.entryTitle}
                                                            </span>
                                                        </span>
                                                        <span className="shrink-0 font-mono text-[11px] text-ink-muted">
                                                            {rev.collection}
                                                        </span>
                                                    </button>
                                                </li>
                                            );
                                        })}
                                    </ul>
                                </div>
                            )}

                            {/* Chronological Activity Log */}
                            <div
                                className="max-h-[640px] overflow-y-auto divide-y divide-border-row"
                                data-testid="mcp-activity-list"
                            >
                                {groupedActivity.length === 0 ? (
                                    <div
                                        className="px-5 py-10 text-center"
                                        data-testid="mcp-activity-empty"
                                    >
                                        <p className="text-[13px] font-medium text-ink">
                                            No matching MCP activity
                                        </p>
                                        <p className="mt-1 text-[12px] text-ink-muted">
                                            {filter === 'all'
                                                ? 'Tool calls from local stdio and remote Streamable HTTP agents appear here in real time.'
                                                : `No ${filter} MCP calls recorded yet.`}
                                        </p>
                                    </div>
                                ) : (
                                    groupedActivity.map((group) => (
                                        <div key={group.day}>
                                            <div className="bg-subtle/40 px-4 py-1.5 text-[10.5px] font-semibold uppercase tracking-[0.06em] text-ink-muted">
                                                {group.day}
                                            </div>
                                            <ul className="divide-y divide-border-row">
                                                {group.items.map((item) => {
                                                    const isSelectedReview =
                                                        item.linkedReviewId !== null &&
                                                        selectedReview?.id === item.linkedReviewId;
                                                    const clickable = item.linkedReviewId !== null;
                                                    return (
                                                        <li
                                                            key={item.id}
                                                            onClick={() => {
                                                                if (item.linkedReviewId !== null) {
                                                                    setSelectedReviewId(
                                                                        item.linkedReviewId,
                                                                    );
                                                                    setActionError(null);
                                                                }
                                                            }}
                                                            className={cn(
                                                                'relative px-4 py-3 transition-colors',
                                                                clickable &&
                                                                    'cursor-pointer hover:bg-interactive-hover',
                                                                isSelectedReview &&
                                                                    'bg-ai-soft/60',
                                                            )}
                                                        >
                                                            {isSelectedReview && (
                                                                <span
                                                                    className="pointer-events-none absolute inset-y-1 left-0 w-[3px] rounded-r-[3px] bg-ai"
                                                                    aria-hidden="true"
                                                                />
                                                            )}
                                                            <div className="flex items-start gap-2.5">
                                                                <span
                                                                    className={cn(
                                                                        'mt-1.5 h-2 w-2 shrink-0 rounded-full',
                                                                        item.statusKind === 'held'
                                                                            ? 'bg-ai'
                                                                            : item.statusKind ===
                                                                                'failed'
                                                                              ? 'border-[1.5px] border-danger bg-transparent'
                                                                              : 'border-[1.5px] border-published bg-transparent',
                                                                    )}
                                                                    aria-hidden="true"
                                                                />
                                                                <div className="min-w-0 flex-1 space-y-1.5">
                                                                    <div className="flex items-center justify-between gap-2">
                                                                        <code className="truncate font-mono text-[13px] font-semibold text-ink">
                                                                            {item.toolName}
                                                                        </code>
                                                                        <span
                                                                            className="shrink-0 font-mono text-[11px] text-ink-muted tabular-nums"
                                                                            title={item.createdAt}
                                                                        >
                                                                            {item.createdTimeLabel}
                                                                        </span>
                                                                    </div>

                                                                    <p
                                                                        className="truncate text-[12px] text-ink-secondary"
                                                                        title={
                                                                            item.targetPath ||
                                                                            item.summary
                                                                        }
                                                                    >
                                                                        {item.targetPath ||
                                                                            item.summary}
                                                                    </p>

                                                                    <div className="flex flex-wrap items-center justify-between gap-2 pt-0.5">
                                                                        <div className="flex flex-wrap items-center gap-1.5">
                                                                            <span
                                                                                className={cn(
                                                                                    'inline-flex items-center gap-1 rounded-xs border px-1.5 py-0.5 text-[11px] font-medium',
                                                                                    item.statusKind ===
                                                                                        'held'
                                                                                        ? 'border-ai-border bg-ai-soft text-ai'
                                                                                        : item.statusKind ===
                                                                                            'failed'
                                                                                          ? 'border-danger-border bg-danger-soft text-danger'
                                                                                          : 'border-published/25 bg-published-soft text-published',
                                                                                )}
                                                                            >
                                                                                {item.statusKind ===
                                                                                'held' ? (
                                                                                    <PauseCircle className="h-3 w-3" />
                                                                                ) : item.statusKind ===
                                                                                  'failed' ? (
                                                                                    <XCircle className="h-3 w-3" />
                                                                                ) : (
                                                                                    <CheckCircle2 className="h-3 w-3" />
                                                                                )}
                                                                                <span>
                                                                                    {
                                                                                        item.statusLabel
                                                                                    }
                                                                                </span>
                                                                            </span>

                                                                            <span className="inline-flex items-center rounded-xs border border-border bg-subtle px-1.5 py-0.5 font-mono text-[11px] text-ink-secondary">
                                                                                {
                                                                                    item.transportBadge
                                                                                }
                                                                            </span>
                                                                        </div>

                                                                        {item.durationMs !==
                                                                            null && (
                                                                            <span className="font-mono text-[11px] text-ink-muted tabular-nums">
                                                                                {item.durationMs} ms
                                                                            </span>
                                                                        )}
                                                                    </div>
                                                                </div>
                                                            </div>
                                                        </li>
                                                    );
                                                })}
                                            </ul>
                                        </div>
                                    ))
                                )}
                            </div>
                        </section>

                        {/* Right Column: Selected Draft Diff & Approval Actions (`frame:1f1inwko08`) */}
                        {selectedReview ? (
                            <section
                                className="overflow-hidden rounded-xl border border-border bg-surface"
                                data-testid="ai-review-detail"
                            >
                                <div className="space-y-4 p-5">
                                    {/* Draft Header */}
                                    <div className="flex flex-wrap items-start justify-between gap-3">
                                        <div className="min-w-0 space-y-1">
                                            <h2 className="text-[18px] font-semibold tracking-[-0.015em] text-ink leading-snug">
                                                {selectedReview.entryTitle}
                                            </h2>
                                            <div className="flex flex-wrap items-center gap-x-2 gap-y-0.5 text-[12.5px] text-ink-muted">
                                                <span className="text-ink-secondary">
                                                    {selectedReview.collectionTitle}
                                                </span>
                                                <span aria-hidden="true">·</span>
                                                <code className="font-mono text-[12px] text-ink-secondary">
                                                    {selectedReview.entryUri ||
                                                        `/${selectedReview.entrySlug}`}
                                                </code>
                                                <span aria-hidden="true">·</span>
                                                <span>{selectedReview.actorLabel}</span>
                                                <span aria-hidden="true">·</span>
                                                <span
                                                    className="tabular-nums"
                                                    title={selectedReview.createdAt}
                                                >
                                                    {selectedReview.createdRelative}
                                                </span>
                                            </div>
                                        </div>

                                        <div className="flex items-center gap-2">
                                            {selectedReview.isAiAuthored && (
                                                <span className="inline-flex items-center gap-1.5 rounded-sm border border-ai-border bg-ai-soft px-2.5 py-1 text-[11.5px] font-medium text-ai">
                                                    <Sparkles className="h-3.5 w-3.5" />
                                                    <span>AI-authored</span>
                                                </span>
                                            )}
                                            {selectedReview.status !== 'in_review' && (
                                                <span
                                                    className={cn(
                                                        'inline-flex items-center rounded-sm border px-2 py-0.5 text-[11.5px] font-medium capitalize',
                                                        selectedReview.status === 'approved'
                                                            ? 'border-published/25 bg-published-soft text-published'
                                                            : 'border-border bg-subtle text-ink-secondary',
                                                    )}
                                                >
                                                    {selectedReview.status}
                                                </span>
                                            )}
                                        </div>
                                    </div>

                                    {/* AI Violet Policy Banner (`frame:1f1inwko08`) */}
                                    <div
                                        className="flex items-start gap-3 rounded-lg border border-ai-border bg-ai-soft px-4 py-3"
                                        data-testid="ai-policy-banner"
                                    >
                                        <ShieldAlert
                                            className="mt-0.5 h-4 w-4 shrink-0 text-ai"
                                            strokeWidth={1.75}
                                        />
                                        <div className="min-w-0 space-y-0.5">
                                            <div className="text-[13px] font-semibold text-ai">
                                                {selectedReview.policyBannerTitle}
                                            </div>
                                            <p className="text-[12.5px] leading-relaxed text-ink-secondary">
                                                {selectedReview.policyBannerBody}
                                            </p>
                                        </div>
                                    </div>

                                    {actionError && (
                                        <div
                                            role="alert"
                                            className="flex items-start gap-2 rounded-md border border-danger-border bg-danger-soft px-3 py-2 text-[12.5px] text-danger"
                                        >
                                            <AlertCircle className="mt-0.5 h-4 w-4 shrink-0" />
                                            <span>{actionError}</span>
                                        </div>
                                    )}

                                    {/* Field Diff Header & Mode Switcher */}
                                    <div className="flex flex-wrap items-center justify-between gap-2 pt-1">
                                        <div className="text-[11px] font-semibold uppercase tracking-[0.07em] text-ink-muted">
                                            Field diff
                                        </div>
                                        <div
                                            role="group"
                                            aria-label="Field diff view mode"
                                            className="inline-flex items-center rounded-md border border-border bg-subtle p-0.5 text-[12px]"
                                        >
                                            <button
                                                type="button"
                                                onClick={() => setDiffViewMode('side-by-side')}
                                                aria-pressed={diffViewMode === 'side-by-side'}
                                                className={cn(
                                                    'inline-flex items-center gap-1.5 rounded-[4px] px-2.5 py-1 font-medium transition-colors cursor-pointer',
                                                    diffViewMode === 'side-by-side'
                                                        ? 'bg-surface text-ink shadow-xs'
                                                        : 'text-ink-muted hover:text-ink',
                                                )}
                                            >
                                                <Columns2 className="h-3.5 w-3.5" />
                                                <span>Side by side</span>
                                            </button>
                                            <button
                                                type="button"
                                                onClick={() => setDiffViewMode('unified')}
                                                aria-pressed={diffViewMode === 'unified'}
                                                className={cn(
                                                    'inline-flex items-center gap-1.5 rounded-[4px] px-2.5 py-1 font-medium transition-colors cursor-pointer',
                                                    diffViewMode === 'unified'
                                                        ? 'bg-surface text-ink shadow-xs'
                                                        : 'text-ink-muted hover:text-ink',
                                                )}
                                            >
                                                <Rows3 className="h-3.5 w-3.5" />
                                                <span>Unified</span>
                                            </button>
                                        </div>
                                    </div>

                                    {/* Reusable FieldDiffViewer */}
                                    {selectedReview.entryExists ? (
                                        <FieldDiffViewer
                                            fields={diffDescriptors}
                                            leftLabel={
                                                selectedReview.isNewEntry ? 'NEW ENTRY' : 'CURRENT'
                                            }
                                            rightLabel="PROPOSED"
                                            viewMode={diffViewMode}
                                            hideSummaryBar
                                            hideLineNumbers
                                            emptyMessage="No field changes detected relative to the previous version."
                                        />
                                    ) : (
                                        <div className="rounded-lg border border-dashed border-border bg-subtle/40 px-4 py-8 text-center text-[13px] text-ink-muted">
                                            This entry has been removed or discarded from disk.
                                        </div>
                                    )}
                                </div>

                                {/* Bottom Action Bar (`frame:1f1inwko08`) */}
                                <div className="flex flex-wrap items-center justify-between gap-3 border-t border-border bg-surface px-5 py-3.5">
                                    <div className="flex flex-wrap items-center gap-2.5">
                                        {selectedReview.status === 'in_review' && (
                                            <Button
                                                type="button"
                                                size="sm"
                                                disabled={
                                                    !selectedReview.canApprove ||
                                                    approvingId !== null
                                                }
                                                onClick={() => void handleApprove(selectedReview)}
                                                data-testid="btn-approve-publish"
                                                className="h-9 gap-1.5 px-3.5 text-[13px]"
                                            >
                                                {approvingId === selectedReview.id ? (
                                                    <Loader2 className="h-3.5 w-3.5 animate-spin" />
                                                ) : (
                                                    <Check className="h-4 w-4" strokeWidth={2} />
                                                )}
                                                <span>
                                                    {approvingId === selectedReview.id
                                                        ? 'Publishing…'
                                                        : 'Approve & publish'}
                                                </span>
                                            </Button>
                                        )}

                                        {selectedReview.entryExists && (
                                            <Button
                                                asChild
                                                variant="outline"
                                                size="sm"
                                                className="h-9 gap-1.5 px-3 text-[13px]"
                                            >
                                                <Link href={selectedReview.editUrl}>
                                                    <SquarePen
                                                        className="h-3.5 w-3.5"
                                                        strokeWidth={1.75}
                                                    />
                                                    <span>Open in editor</span>
                                                </Link>
                                            </Button>
                                        )}
                                    </div>

                                    {selectedReview.status === 'in_review' && (
                                        <Button
                                            type="button"
                                            variant="ghost"
                                            size="sm"
                                            disabled={!selectedReview.canReject || rejecting}
                                            onClick={() => {
                                                setRejectBacklinks(null);
                                                setRejectReason('');
                                                setRejectDialogOpen(true);
                                            }}
                                            data-testid="btn-reject-review"
                                            className="h-9 gap-1.5 px-3 text-[13px] text-danger hover:bg-danger-soft hover:text-danger"
                                        >
                                            <Trash2 className="h-3.5 w-3.5" strokeWidth={1.75} />
                                            <span>
                                                {selectedReview.isNewEntry
                                                    ? 'Reject & discard'
                                                    : 'Reject & revert'}
                                            </span>
                                        </Button>
                                    )}
                                </div>
                            </section>
                        ) : (
                            <section
                                className="flex flex-col items-center justify-center rounded-xl border border-border bg-surface px-8 py-16 text-center"
                                data-testid="ai-inbox-empty"
                            >
                                <span className="grid h-11 w-11 place-items-center rounded-full bg-ai-soft text-ai">
                                    <Sparkles className="h-5 w-5" strokeWidth={1.75} />
                                </span>
                                <h2 className="mt-4 text-[16px] font-semibold text-ink">
                                    Inbox is clear
                                </h2>
                                <p className="mt-1.5 max-w-md text-[13px] leading-relaxed text-ink-secondary">
                                    No AI-authored drafts are waiting for approval. When an MCP
                                    agent proposes a published entry under Draft-only policy, it
                                    will appear here with a field-by-field diff.
                                </p>
                            </section>
                        )}
                    </div>
                </div>
            </StudioLayout>

            {/* 480px Confirm Dialog: Reject & Discard / Revert */}
            <AlertDialog
                open={rejectDialogOpen}
                onOpenChange={(open) => {
                    if (!rejecting) {
                        setRejectDialogOpen(open);
                        if (!open) setRejectBacklinks(null);
                    }
                }}
            >
                <AlertDialogContent>
                    <AlertDialogHeader>
                        <AlertDialogTitle>
                            {selectedReview?.isNewEntry
                                ? `Reject & discard "${selectedReview?.entryTitle}"?`
                                : `Reject & revert "${selectedReview?.entryTitle}"?`}
                        </AlertDialogTitle>
                        <AlertDialogDescription>
                            {selectedReview?.isNewEntry
                                ? 'This rejects the review and permanently removes the AI-authored draft file from disk. The audit log entry is preserved.'
                                : 'This rejects the AI draft and restores the entry to its previous saved snapshot.'}
                        </AlertDialogDescription>
                    </AlertDialogHeader>

                    <div className="space-y-3">
                        <div className="space-y-1.5">
                            <label
                                htmlFor="ai-reject-reason"
                                className="text-[12px] font-medium text-ink-secondary"
                            >
                                Rejection note (optional)
                            </label>
                            <textarea
                                id="ai-reject-reason"
                                rows={3}
                                value={rejectReason}
                                disabled={rejecting}
                                onChange={(e) => setRejectReason(e.target.value)}
                                placeholder="Explain why this draft was rejected…"
                                className="w-full resize-none rounded-md border border-border bg-surface px-3 py-2 text-[13px] text-ink placeholder:text-ink-disabled focus:border-border-focus focus:outline-none focus:ring-2 focus:ring-ring-accent"
                            />
                        </div>

                        {rejectBacklinks && rejectBacklinks.length > 0 && (
                            <div
                                role="alert"
                                className="rounded-md border border-danger-border bg-danger-soft p-3 text-[12px] text-danger space-y-1.5"
                            >
                                <div className="font-semibold">
                                    Referenced by {rejectBacklinks.length} other item(s)
                                </div>
                                <ul className="list-disc pl-4 space-y-0.5 text-ink-secondary">
                                    {rejectBacklinks.map((b) => (
                                        <li key={b.entryId}>
                                            {b.title} ({b.collection})
                                        </li>
                                    ))}
                                </ul>
                            </div>
                        )}
                    </div>

                    <AlertDialogFooter>
                        <AlertDialogCancel disabled={rejecting}>Cancel</AlertDialogCancel>
                        {rejectBacklinks && rejectBacklinks.length > 0 ? (
                            <Button
                                type="button"
                                variant="destructive"
                                disabled={rejecting}
                                onClick={() => void handleRejectConfirm(true)}
                            >
                                {rejecting ? 'Discarding…' : 'Force discard anyway'}
                            </Button>
                        ) : (
                            <Button
                                type="button"
                                variant="destructive"
                                disabled={rejecting}
                                data-testid="confirm-reject-btn"
                                onClick={() => void handleRejectConfirm(false)}
                            >
                                {rejecting
                                    ? 'Rejecting…'
                                    : selectedReview?.isNewEntry
                                      ? 'Reject & discard'
                                      : 'Reject & revert'}
                            </Button>
                        )}
                    </AlertDialogFooter>
                </AlertDialogContent>
            </AlertDialog>
        </>
    );
}
