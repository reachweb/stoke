import * as React from 'react';
import { Head, Link, router, usePage } from '@inertiajs/react';
import {
    AlertCircle,
    Check,
    CheckCircle2,
    Columns2,
    Eye,
    Image as ImageIcon,
    KeyRound,
    Loader2,
    Rows3,
    ShieldAlert,
    ShieldCheck,
    SquarePen,
    Terminal,
    Trash2,
    X,
    XCircle,
} from 'lucide-react';
import { AiIcon } from '@/components/icons/AiIcon';
import { toast } from 'sonner';
import {
    AiApprovalCard,
    type AiApprovalDecisionPayload,
} from '@/components/studio/AiApprovalCard';
import {
    buildEntryFieldDiffs,
    FieldDiffViewer,
    type DiffViewMode,
} from '@/components/studio/FieldDiffViewer';
import { StatusChip } from '@/components/studio/StatusChip';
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
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Textarea } from '@/components/ui/textarea';
import { StudioLayout } from '@/layouts/StudioLayout';
import { buildJsonHeaders, cpFetch } from '@/lib/csrf';
import { usePollingFallback } from '@/lib/echo';
import { cn } from '@/lib/utils';
import type {
    AiActiveWorkflowDto,
    AiAltTextProposalDto,
    AiSeoProposalDto,
} from '@/types/ai';
import type { FieldType, ResolvedFieldDef } from '@/types/blueprint';
import type { SharedPageProps } from '@/types/inertia';

export interface McpActivityRowDto {
    id: number;
    source?: 'mcp' | 'builtin_ai' | string;
    toolName: string;
    rawAction: string;
    actorId: string | null;
    actorLabel: string;
    transport: string;
    transportBadge: string;
    targetPath: string | null;
    summary: string;
    subtitle?: string;
    outcome: string;
    statusKind: 'held' | 'passed' | 'failed';
    statusLabel: string;
    durationMs: number | null;
    model?: string | null;
    totalTokens?: number | null;
    usageLabel?: string | null;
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
    mcpCount?: number;
    builtinAiCount?: number;
    heldCount: number;
    failedCount: number;
    passedCount: number;
    altTextProposalsCount?: number;
    seoProposalsCount?: number;
    activeWorkflowsCount?: number;
    draftOnlyPolicy: boolean;
    canManageTokens: boolean;
}

export interface AiInboxPayload {
    activity: McpActivityRowDto[];
    reviews: AiReviewItemDto[];
    workflows?: AiActiveWorkflowDto[];
    altTextProposals?: AiAltTextProposalDto[];
    seoProposals?: AiSeoProposalDto[];
    summary: AiInboxSummaryDto;
    tokensUrl: string;
    approveAllAltUrl?: string;
}

type AiInboxPageProps = SharedPageProps & AiInboxPayload;
type InboxTab = 'activity' | 'drafts' | 'alt-text' | 'seo';
type ActivityFilter = 'all' | 'held' | 'failed';
type SourceFilter = 'all' | 'mcp' | 'builtin_ai';

interface BacklinkWarningItem {
    entryId: string;
    title: string;
    collection: string;
}

function resolveRowSource(row: McpActivityRowDto): 'mcp' | 'builtin_ai' {
    if (row.source === 'builtin_ai') return 'builtin_ai';
    if (row.source === 'mcp') return 'mcp';
    if (
        row.transport === 'laravel_ai' ||
        row.rawAction.startsWith('ai.') ||
        row.rawAction.startsWith('cp.ai.')
    ) {
        return 'builtin_ai';
    }
    return 'mcp';
}

function proposalHasNonAltChanges(proposal: AiAltTextProposalDto): boolean {
    return Boolean(
        proposal.hasNonAltPatch ||
            proposal.clearAlt ||
            proposal.clearCaption ||
            proposal.clearCredit ||
            (proposal.proposedSite && proposal.proposedSite.trim().length > 0) ||
            (proposal.proposedAltBySite &&
                Object.keys(proposal.proposedAltBySite).length > 0) ||
            (proposal.proposedCaption && proposal.proposedCaption.trim().length > 0) ||
            (proposal.proposedCredit && proposal.proposedCredit.trim().length > 0) ||
            proposal.proposedFocalPoint,
    );
}

function formatCompactTokens(tokens: number): string {
    if (tokens >= 1000) {
        const k = tokens / 1000;
        const formatted = k >= 100 ? Math.round(k).toString() : k.toFixed(1).replace(/\.0$/, '');
        return `${formatted}k tokens`;
    }
    return `${tokens} ${tokens === 1 ? 'token' : 'tokens'}`;
}

function getInitialTab(
    pendingReviewsCount: number,
    altProposalsCount: number,
    seoProposalsCount: number,
    activityCount: number,
): InboxTab {
    if (typeof window !== 'undefined') {
        const param = new URLSearchParams(window.location.search).get('tab');
        if (param === 'alt_text') return 'alt-text';
        if (param === 'activity' || param === 'drafts' || param === 'alt-text' || param === 'seo') {
            return param;
        }
    }
    if (pendingReviewsCount > 0) return 'drafts';
    if (altProposalsCount > 0) return 'alt-text';
    if (seoProposalsCount > 0) return 'seo';
    if (activityCount > 0) return 'activity';
    return 'drafts';
}

const EMPTY_ACTIVITY: McpActivityRowDto[] = [];
const EMPTY_REVIEWS: AiReviewItemDto[] = [];
const EMPTY_WORKFLOWS: AiActiveWorkflowDto[] = [];
const EMPTY_ALT_PROPOSALS: AiAltTextProposalDto[] = [];
const EMPTY_SEO_PROPOSALS: AiSeoProposalDto[] = [];

const BATCH_PROGRESS_RELOAD_PROPS = [
    'workflows',
    'altTextProposals',
    'seoProposals',
    'aiPendingCount',
];

const LIVE_RELOAD_PROPS = [
    'activity',
    'reviews',
    'summary',
    ...BATCH_PROGRESS_RELOAD_PROPS,
];

/**
 * Control Panel AI / MCP Activity Log, Durable Workflows & Approval Inbox
 * (`T5.7` + `R8.1` Wave 6, Paraframe `frame:1f1inwko08`, `frame:vwfyyoovh6`,
 * `frame:tkjr7j60pm`, `frame:yldnzt3nrn`).
 */
export default function AiInboxPage() {
    const props = usePage<AiInboxPageProps>().props;
    const cpPrefix = (props.brand?.cpPrefix || '/cp').replace(/\/+$/, '');
    const activity = props.activity ?? EMPTY_ACTIVITY;
    const reviews = props.reviews ?? EMPTY_REVIEWS;
    const workflows = props.workflows ?? EMPTY_WORKFLOWS;
    const altTextProposals = props.altTextProposals ?? EMPTY_ALT_PROPOSALS;
    const seoProposals = props.seoProposals ?? EMPTY_SEO_PROPOSALS;
    const summary = props.summary ?? {
        totalCallsToday: 0,
        totalCalls: 0,
        heldCount: 0,
        failedCount: 0,
        passedCount: 0,
        draftOnlyPolicy: false,
        canManageTokens: false,
    };
    const tokensUrl = props.tokensUrl || `${cpPrefix}/settings/tokens`;
    const approveAllAltUrl = props.approveAllAltUrl || `${cpPrefix}/ai/proposals/approve-all`;

    const pendingReviews = React.useMemo(
        () => reviews.filter((r) => r.status === 'in_review'),
        [reviews],
    );

    const [activeTab, setActiveTab] = React.useState<InboxTab>(() =>
        getInitialTab(
            pendingReviews.length,
            altTextProposals.length,
            seoProposals.length,
            activity.length,
        ),
    );
    const [filter, setFilter] = React.useState<ActivityFilter>('all');
    const [sourceFilter, setSourceFilter] = React.useState<SourceFilter>('all');
    const [diffViewMode, setDiffViewMode] = React.useState<DiffViewMode>('side-by-side');

    const [selectedReviewId, setSelectedReviewId] = React.useState<number | null>(
        () => pendingReviews[0]?.id ?? null,
    );
    const [selectedSeoId, setSelectedSeoId] = React.useState<number | null>(
        () => seoProposals[0]?.id ?? null,
    );

    // Editable alt-text drafts keyed by proposal ID
    const [altDrafts, setAltDrafts] = React.useState<Record<number, string>>({});
    // Editable SEO fields for the selected SEO proposal
    const [seoTitleDraft, setSeoTitleDraft] = React.useState('');
    const [seoDescDraft, setSeoDescDraft] = React.useState('');

    // Busy states
    const [approvingId, setApprovingId] = React.useState<number | null>(null);
    const [rejectTarget, setRejectTarget] = React.useState<AiReviewItemDto | null>(null);
    const [rejectReason, setRejectReason] = React.useState('');
    const [rejecting, setRejecting] = React.useState(false);
    const [rejectBacklinks, setRejectBacklinks] = React.useState<BacklinkWarningItem[] | null>(
        null,
    );
    const [actionError, setActionError] = React.useState<string | null>(null);
    const [busyProposalId, setBusyProposalId] = React.useState<number | null>(null);
    const [approvingAllAlt, setApprovingAllAlt] = React.useState(false);
    const [busyWorkflowRunId, setBusyWorkflowRunId] = React.useState<string | null>(null);
    const [workflowStagedDecisions, setWorkflowStagedDecisions] = React.useState<
        Record<string, Record<string, AiApprovalDecisionPayload>>
    >({});
    const tabRefs = React.useRef<Array<HTMLButtonElement | null>>([]);
    const mountedRef = React.useRef(true);

    React.useEffect(() => {
        mountedRef.current = true;
        return () => {
            mountedRef.current = false;
        };
    }, []);

    const anyAltActionBusy = approvingAllAlt || busyProposalId !== null;

    // Advance selection strictly among pending reviews so approving/rejecting moves to the next
    // pending draft and reveals "Inbox is clear" when the queue empties.
    React.useEffect(() => {
        setSelectedReviewId((prev) => {
            if (prev !== null && pendingReviews.some((r) => r.id === prev)) {
                return prev;
            }
            return pendingReviews[0]?.id ?? null;
        });
    }, [pendingReviews]);

    React.useEffect(() => {
        setSelectedSeoId((prev) => {
            if (prev !== null && seoProposals.some((p) => p.id === prev)) {
                return prev;
            }
            return seoProposals[0]?.id ?? null;
        });
    }, [seoProposals]);

    React.useEffect(() => {
        const validIds = new Set(altTextProposals.map((p) => p.id));
        setAltDrafts((prev) => {
            let changed = false;
            const next: Record<number, string> = {};
            for (const [idStr, val] of Object.entries(prev)) {
                const idNum = Number(idStr);
                if (validIds.has(idNum)) {
                    next[idNum] = val;
                } else {
                    changed = true;
                }
            }
            for (const p of altTextProposals) {
                if (!(p.id in next)) {
                    next[p.id] = p.proposedAlt;
                    changed = true;
                }
            }
            return changed ? next : prev;
        });
    }, [altTextProposals]);

    const selectedSeoProposal = React.useMemo(
        () => seoProposals.find((p) => p.id === selectedSeoId) ?? seoProposals[0] ?? null,
        [selectedSeoId, seoProposals],
    );

    React.useEffect(() => {
        setSeoTitleDraft(selectedSeoProposal?.proposedTitle ?? '');
        setSeoDescDraft(selectedSeoProposal?.proposedDescription ?? '');
    }, [
        selectedSeoProposal?.id,
        selectedSeoProposal?.proposedTitle,
        selectedSeoProposal?.proposedDescription,
    ]);

    // Graceful HTTP polling fallback whenever Reverb WebSockets are disabled or offline.
    const { status: realtimeStatus, isPolling } = usePollingFallback(() => {
        if (mountedRef.current) {
            router.reload({ only: LIVE_RELOAD_PROPS });
        }
    }, 4000);

    const selectedReview = React.useMemo(
        () => pendingReviews.find((r) => r.id === selectedReviewId) ?? pendingReviews[0] ?? null,
        [pendingReviews, selectedReviewId],
    );

    const sourceCounts = React.useMemo(() => {
        let mcp = 0;
        let builtin = 0;
        for (const row of activity) {
            if (resolveRowSource(row) === 'builtin_ai') {
                builtin += 1;
            } else {
                mcp += 1;
            }
        }
        return {
            all: summary.totalCalls ?? activity.length,
            mcp: summary.mcpCount ?? mcp,
            builtin: summary.builtinAiCount ?? builtin,
        };
    }, [activity, summary.builtinAiCount, summary.mcpCount, summary.totalCalls]);

    const filteredActivity = React.useMemo(() => {
        return activity.filter((item) => {
            if (sourceFilter !== 'all' && resolveRowSource(item) !== sourceFilter) {
                return false;
            }
            if (filter === 'held') return item.statusKind === 'held';
            if (filter === 'failed') return item.statusKind === 'failed';
            return true;
        });
    }, [activity, filter, sourceFilter]);

    // Tab 2's MCP activity rail filters only by outcome (`filter`), never silently by Tab 1's `sourceFilter`.
    const draftsFilteredActivity = React.useMemo(() => {
        return activity.filter((item) => {
            if (filter === 'held') return item.statusKind === 'held';
            if (filter === 'failed') return item.statusKind === 'failed';
            return true;
        });
    }, [activity, filter]);

    const groupedActivity = React.useMemo(() => {
        const groups: Array<{ day: string; items: McpActivityRowDto[] }> = [];
        for (const row of draftsFilteredActivity) {
            const last = groups[groups.length - 1];
            if (last && last.day === row.createdDayGroup) {
                last.items.push(row);
            } else {
                groups.push({ day: row.createdDayGroup, items: [row] });
            }
        }
        return groups;
    }, [draftsFilteredActivity]);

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

    const activeWorkflowRows = React.useMemo(
        () =>
            workflows.filter(
                (w) => w.status === 'pending' || w.status === 'running' || w.status === 'waiting',
            ),
        [workflows],
    );
    const hasActiveBatchWorkflow = React.useMemo(
        () =>
            activeWorkflowRows.some(
                (w) => w.kind === 'bulk_alt_text' || w.kind === 'bulk_seo',
            ),
        [activeWorkflowRows],
    );

    const batchPollInFlightRef = React.useRef(false);

    // Poll lightweight progress props every 2.5s while any batch alt-text or SEO workflow is
    // active (even when Reverb is connected) so progress bars never lag 1 step behind `workflow_steps`.
    // Skips ticks when the tab is hidden or a previous reload is still in flight.
    React.useEffect(() => {
        if (!hasActiveBatchWorkflow) {
            batchPollInFlightRef.current = false;
            return;
        }
        const triggerReload = () => {
            if (!mountedRef.current || batchPollInFlightRef.current) return;
            if (typeof document !== 'undefined' && document.visibilityState === 'hidden') return;
            batchPollInFlightRef.current = true;
            router.reload({
                only: BATCH_PROGRESS_RELOAD_PROPS,
                onFinish: () => {
                    batchPollInFlightRef.current = false;
                },
            });
        };
        const timer = setInterval(triggerReload, 2500);
        const onVisibilityChange = () => {
            if (document.visibilityState === 'visible') {
                triggerReload();
            }
        };
        if (typeof document !== 'undefined') {
            document.addEventListener('visibilitychange', onVisibilityChange);
        }
        return () => {
            clearInterval(timer);
            if (typeof document !== 'undefined') {
                document.removeEventListener('visibilitychange', onVisibilityChange);
            }
            batchPollInFlightRef.current = false;
        };
    }, [hasActiveBatchWorkflow]);

    const recentCompletedWorkflows = React.useMemo(
        () =>
            workflows
                .filter(
                    (w) =>
                        w.status !== 'pending' && w.status !== 'running' && w.status !== 'waiting',
                )
                .slice(0, 3),
        [workflows],
    );

    const handleApprove = async (review: AiReviewItemDto) => {
        if (approvingId !== null || rejecting || !review.canApprove) return;
        setApprovingId(review.id);
        setActionError(null);
        try {
            const resp = await cpFetch(
                review.approveUrl,
                {
                    method: 'POST',
                    credentials: 'same-origin',
                    headers: buildJsonHeaders(),
                    body: JSON.stringify({}),
                },
                { cpPrefix },
            );
            if (!mountedRef.current) return;
            const body = (await resp.json().catch(() => ({}))) as {
                ok?: boolean;
                message?: string;
            };
            if (!mountedRef.current) return;
            if (!resp.ok || !body.ok) {
                const msg = body.message || `Approval failed (HTTP ${resp.status}).`;
                setActionError(msg);
                toast.error(msg);
                return;
            }
            toast.success(body.message || `Approved and published "${review.entryTitle}".`);
            router.reload({ only: LIVE_RELOAD_PROPS });
        } catch {
            if (!mountedRef.current) return;
            const msg = 'Network error while approving draft.';
            setActionError(msg);
            toast.error(msg);
        } finally {
            if (mountedRef.current) {
                setApprovingId(null);
            }
        }
    };

    const handleRejectConfirm = async (force: boolean = false) => {
        const target = rejectTarget;
        if (!target || rejecting || approvingId !== null) return;
        setRejecting(true);
        setActionError(null);
        try {
            const resp = await cpFetch(
                target.rejectUrl,
                {
                    method: 'POST',
                    credentials: 'same-origin',
                    headers: buildJsonHeaders(),
                    body: JSON.stringify({
                        reason: rejectReason.trim() || null,
                        force,
                    }),
                },
                { cpPrefix },
            );
            if (!mountedRef.current) return;
            const body = (await resp.json().catch(() => ({}))) as {
                ok?: boolean;
                error?: string;
                message?: string;
                backlinks?: BacklinkWarningItem[];
            };
            if (!mountedRef.current) return;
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
            toast.success(body.message || `Rejected "${target.entryTitle}".`);
            setRejectTarget(null);
            setRejectReason('');
            setRejectBacklinks(null);
            router.reload({ only: LIVE_RELOAD_PROPS });
        } catch {
            if (!mountedRef.current) return;
            const msg = 'Network error while rejecting draft.';
            setActionError(msg);
            toast.error(msg);
        } finally {
            if (mountedRef.current) {
                setRejecting(false);
            }
        }
    };

    const submitWorkflowDecisions = async (
        workflow: AiActiveWorkflowDto,
        byId: Record<string, AiApprovalDecisionPayload>,
    ) => {
        if (!workflow.decideUrl || busyWorkflowRunId) return;
        setBusyWorkflowRunId(workflow.runId);
        try {
            const resp = await cpFetch(
                workflow.decideUrl,
                {
                    method: 'POST',
                    credentials: 'same-origin',
                    headers: buildJsonHeaders(),
                    body: JSON.stringify({ byId }),
                },
                { cpPrefix },
            );
            if (!mountedRef.current) return;
            const body = (await resp.json().catch(() => ({}))) as {
                ok?: boolean;
                message?: string;
            };
            if (!mountedRef.current) return;
            if (!resp.ok || !body.ok) {
                toast.error(body.message || `Could not submit workflow decision (${resp.status}).`);
                return;
            }
            const allRejected = Object.values(byId).every((d) => d.action === 'reject');
            toast.success(
                body.message ||
                    (allRejected
                        ? 'Rejected workflow step.'
                        : 'Approved and resumed workflow.'),
            );
            setWorkflowStagedDecisions((prev) => {
                if (!(workflow.runId in prev)) return prev;
                const next = { ...prev };
                delete next[workflow.runId];
                return next;
            });
            router.reload({ only: LIVE_RELOAD_PROPS });
        } catch {
            if (mountedRef.current) {
                toast.error('Network error while submitting workflow decision.');
            }
        } finally {
            if (mountedRef.current) {
                setBusyWorkflowRunId(null);
            }
        }
    };

    const handleDecideWorkflowApproval = async (
        workflow: AiActiveWorkflowDto,
        callId: string,
        decision: AiApprovalDecisionPayload,
    ) => {
        if (workflow.pendingApprovals.length <= 1) {
            await submitWorkflowDecisions(workflow, { [callId]: decision });
            return;
        }
        if (!workflow.canApprove) {
            const byId: Record<string, AiApprovalDecisionPayload> = {};
            for (const a of workflow.pendingApprovals) {
                byId[a.id] = { action: 'reject', reason: decision.reason };
            }
            await submitWorkflowDecisions(workflow, byId);
            return;
        }
        setWorkflowStagedDecisions((prev) => ({
            ...prev,
            [workflow.runId]: {
                ...(prev[workflow.runId] ?? {}),
                [callId]: decision,
            },
        }));
    };

    const handleCancelWorkflow = async (workflow: AiActiveWorkflowDto) => {
        if (!workflow.canCancel || busyWorkflowRunId) return;
        setBusyWorkflowRunId(workflow.runId);
        try {
            const resp = await cpFetch(
                workflow.cancelUrl,
                {
                    method: 'POST',
                    credentials: 'same-origin',
                    headers: buildJsonHeaders(),
                    body: JSON.stringify({}),
                },
                { cpPrefix },
            );
            if (!mountedRef.current) return;
            const body = (await resp.json().catch(() => ({}))) as {
                ok?: boolean;
                message?: string;
            };
            if (!mountedRef.current) return;
            if (!resp.ok || !body.ok) {
                toast.error(body.message || `Could not cancel workflow (${resp.status}).`);
                return;
            }
            toast.success(body.message || 'Workflow cancelled.');
            router.reload({ only: LIVE_RELOAD_PROPS });
        } catch {
            if (mountedRef.current) {
                toast.error('Network error while cancelling workflow.');
            }
        } finally {
            if (mountedRef.current) {
                setBusyWorkflowRunId(null);
            }
        }
    };

    const handleApproveAltProposal = async (proposal: AiAltTextProposalDto) => {
        if (anyAltActionBusy || !proposal.canDecide) return;
        const rawDraft = altDrafts[proposal.id] ?? proposal.proposedAlt;
        const alt = rawDraft.trim();
        const hasNonAlt = proposalHasNonAltChanges(proposal);
        const hasProposedAlt = proposal.hasProposedAlt ?? proposal.proposedAlt.trim().length > 0;
        const canApproveEmptyAlt = Boolean(proposal.clearAlt || (!hasProposedAlt && hasNonAlt));
        if (!alt && !canApproveEmptyAlt) {
            toast.error('Alt text cannot be empty.');
            return;
        }
        const isEdited = alt !== proposal.proposedAlt.trim();
        const payload: Record<string, unknown> = {};
        if (isEdited || hasProposedAlt) {
            payload.alt = alt;
        }
        setBusyProposalId(proposal.id);
        try {
            const resp = await cpFetch(
                proposal.approveUrl,
                {
                    method: 'POST',
                    credentials: 'same-origin',
                    headers: buildJsonHeaders(),
                    body: JSON.stringify(payload),
                },
                { cpPrefix },
            );
            if (!mountedRef.current) return;
            const body = (await resp.json().catch(() => ({}))) as {
                ok?: boolean;
                message?: string;
            };
            if (!mountedRef.current) return;
            if (!resp.ok || !body.ok) {
                toast.error(body.message || `Could not approve alt text (${resp.status}).`);
                return;
            }
            toast.success(body.message || `Saved metadata for "${proposal.filename}".`);
            router.reload({ only: LIVE_RELOAD_PROPS });
        } catch {
            if (mountedRef.current) {
                toast.error('Network error while approving alt text.');
            }
        } finally {
            if (mountedRef.current) {
                setBusyProposalId(null);
            }
        }
    };

    const handleRejectProposal = async (proposalId: number, rejectUrl: string, label: string) => {
        if (anyAltActionBusy) return;
        setBusyProposalId(proposalId);
        try {
            const resp = await cpFetch(
                rejectUrl,
                {
                    method: 'POST',
                    credentials: 'same-origin',
                    headers: buildJsonHeaders(),
                    body: JSON.stringify({}),
                },
                { cpPrefix },
            );
            if (!mountedRef.current) return;
            const body = (await resp.json().catch(() => ({}))) as {
                ok?: boolean;
                message?: string;
            };
            if (!mountedRef.current) return;
            if (!resp.ok || !body.ok) {
                toast.error(body.message || `Could not reject proposal (${resp.status}).`);
                return;
            }
            toast.success(body.message || `Rejected ${label}.`);
            router.reload({ only: LIVE_RELOAD_PROPS });
        } catch {
            if (mountedRef.current) {
                toast.error('Network error while rejecting proposal.');
            }
        } finally {
            if (mountedRef.current) {
                setBusyProposalId(null);
            }
        }
    };

    const bulkEligibleAltProposals = React.useMemo(
        () => altTextProposals.filter((p) => !proposalHasNonAltChanges(p)),
        [altTextProposals],
    );

    const handleApproveAllAlt = async () => {
        if (anyAltActionBusy || altTextProposals.length === 0) return;

        if (bulkEligibleAltProposals.length === 0) {
            toast.warning(
                'All pending proposals include additional metadata changes and must be reviewed individually.',
            );
            return;
        }

        // Forward any inline user edits in `altDrafts` for alt-only proposals so bulk approval
        // never clobbers edits or silently commits non-alt metadata mutations.
        const overrides: Record<string, string> = {};
        for (const p of bulkEligibleAltProposals) {
            const draft = (altDrafts[p.id] ?? p.proposedAlt).trim();
            if (!draft) {
                toast.error(`Alt text for "${p.filename}" cannot be empty.`);
                return;
            }
            if (draft !== p.proposedAlt.trim()) {
                overrides[String(p.id)] = draft;
            }
        }

        setApprovingAllAlt(true);
        try {
            const resp = await cpFetch(
                approveAllAltUrl,
                {
                    method: 'POST',
                    credentials: 'same-origin',
                    headers: buildJsonHeaders(),
                    body: JSON.stringify({ kind: 'alt_text', overrides }),
                },
                { cpPrefix },
            );
            if (!mountedRef.current) return;
            const body = (await resp.json().catch(() => ({}))) as {
                ok?: boolean;
                approvedCount?: number;
                failedCount?: number;
                skippedCount?: number;
                message?: string;
            };
            if (!mountedRef.current) return;
            if (!resp.ok || !body.ok) {
                toast.error(body.message || `Bulk approval failed (${resp.status}).`);
                return;
            }
            const approved = body.approvedCount ?? 0;
            const failed = body.failedCount ?? 0;
            const skipped = body.skippedCount ?? 0;
            if (approved === 0 && failed > 0) {
                toast.error(
                    body.message || `Could not approve ${failed} alt-text proposal(s).`,
                );
            } else if (failed > 0 || skipped > 0) {
                toast.warning(
                    body.message ||
                        (skipped > 0
                            ? `Approved ${approved} alt-text proposal(s); ${skipped} require individual review.`
                            : `Approved ${approved} alt-text proposal(s), but ${failed} failed.`),
                );
            } else {
                toast.success(body.message || 'Approved all alt-text proposals.');
            }
            router.reload({ only: LIVE_RELOAD_PROPS });
        } catch {
            if (mountedRef.current) {
                toast.error('Network error while approving all alt-text proposals.');
            }
        } finally {
            if (mountedRef.current) {
                setApprovingAllAlt(false);
            }
        }
    };

    const handleApproveSeoProposal = async (proposal: AiSeoProposalDto) => {
        if (anyAltActionBusy || !proposal.canDecide) return;
        if (!seoTitleDraft.trim() && !seoDescDraft.trim()) {
            toast.error('Enter a meta title or meta description before applying.');
            return;
        }
        setBusyProposalId(proposal.id);
        try {
            const resp = await cpFetch(
                proposal.approveUrl,
                {
                    method: 'POST',
                    credentials: 'same-origin',
                    headers: buildJsonHeaders(),
                    body: JSON.stringify({
                        seoTitle: seoTitleDraft.trim(),
                        seoDescription: seoDescDraft.trim(),
                    }),
                },
                { cpPrefix },
            );
            if (!mountedRef.current) return;
            const body = (await resp.json().catch(() => ({}))) as {
                ok?: boolean;
                message?: string;
            };
            if (!mountedRef.current) return;
            if (!resp.ok || !body.ok) {
                toast.error(body.message || `Could not apply SEO metadata (${resp.status}).`);
                return;
            }
            toast.success(body.message || `Applied SEO update to "${proposal.entryTitle}".`);
            router.reload({ only: LIVE_RELOAD_PROPS });
        } catch {
            if (mountedRef.current) {
                toast.error('Network error while applying SEO metadata.');
            }
        } finally {
            if (mountedRef.current) {
                setBusyProposalId(null);
            }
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

    const tabs: Array<{ id: InboxTab; label: string; count?: number }> = [
        { id: 'activity', label: 'Activity' },
        { id: 'drafts', label: 'Drafts & translations', count: pendingReviews.length },
        { id: 'alt-text', label: 'Alt text', count: altTextProposals.length },
        { id: 'seo', label: 'SEO metadata', count: seoProposals.length },
    ];

    return (
        <>
            <Head title="AI / MCP Inbox" />

            <StudioLayout
                activeSection="ai-inbox"
                breadcrumbs={[{ label: 'System' }, { label: 'AI / MCP Inbox' }]}
            >
                <div className="mx-auto max-w-[1320px] space-y-5">
                    {/* Page Header (`frame:vwfyyoovh6`, `frame:tkjr7j60pm`, `frame:yldnzt3nrn`) */}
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
                            <p className="text-[13px] text-ink-secondary">
                                MCP agents, built-in AI workflows, and drafts awaiting review.
                            </p>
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

                    {/* Active Workflows Strip (`frame:vwfyyoovh6`, `frame:tkjr7j60pm`, `frame:yldnzt3nrn`) */}
                    {workflows.length > 0 && (
                        <section
                            data-testid="ai-active-workflows-strip"
                            aria-label="Active workflows"
                            className="space-y-2.5 rounded-xl border border-border bg-surface p-4"
                        >
                            <div className="flex items-center justify-between">
                                <h2 className="text-[11px] font-semibold uppercase tracking-[0.07em] text-ink-muted">
                                    Active workflows
                                </h2>
                                <span className="font-mono text-[11px] text-ink-muted tabular-nums">
                                    {activeWorkflowRows.length} running
                                </span>
                            </div>

                            {activeWorkflowRows.length > 0 && (
                                <div className="space-y-2.5">
                                    {activeWorkflowRows.map((wf) => {
                                        const isBusy = busyWorkflowRunId === wf.runId;
                                        const isBatchProgress =
                                            (wf.kind === 'bulk_alt_text' ||
                                                wf.kind === 'bulk_seo') &&
                                            wf.totalItems != null &&
                                            wf.totalItems > 0;
                                        const totalItems = wf.totalItems ?? 0;
                                        const processedItems = isBatchProgress
                                            ? Math.max(
                                                  0,
                                                  Math.min(wf.processedItems ?? 0, totalItems),
                                              )
                                            : 0;
                                        const progressPercent =
                                            isBatchProgress && totalItems > 0
                                                ? Math.round((processedItems / totalItems) * 100)
                                                : 0;

                                        if (isBatchProgress) {
                                            const metaParts: string[] = [];
                                            if (wf.model) {
                                                metaParts.push(wf.model);
                                            }
                                            if (wf.totalTokens != null && wf.totalTokens > 0) {
                                                metaParts.push(
                                                    formatCompactTokens(wf.totalTokens),
                                                );
                                            }
                                            if (wf.failedItems != null && wf.failedItems > 0) {
                                                metaParts.push(`${wf.failedItems} failed`);
                                            }
                                            if (metaParts.length === 0 && wf.subtitle) {
                                                metaParts.push(wf.subtitle);
                                            }
                                            metaParts.push(wf.createdRelative);

                                            return (
                                                <div
                                                    key={wf.runId}
                                                    data-testid={`workflow-row-${wf.runId}`}
                                                    className="flex flex-wrap items-center gap-x-3 gap-y-2 rounded-lg border border-border bg-canvas/50 px-3.5 py-2.5"
                                                >
                                                    <div className="flex min-w-0 items-center gap-2">
                                                        <AiIcon
                                                            className="h-4 w-4 shrink-0 text-ai"
                                                            strokeWidth={1.75}
                                                            aria-hidden="true"
                                                        />
                                                        <span className="truncate text-[13px] font-semibold text-ink">
                                                            {wf.title}
                                                        </span>
                                                        {wf.status === 'pending' && (
                                                            <span className="inline-flex shrink-0 items-center gap-1 rounded-xs border border-ai-border bg-ai-soft px-1.5 py-0.5 text-[10.5px] font-medium text-ai">
                                                                Queued
                                                            </span>
                                                        )}
                                                    </div>

                                                    <div className="flex min-w-[160px] flex-1 items-center gap-2.5">
                                                        <div
                                                            role="progressbar"
                                                            aria-label={wf.title}
                                                            aria-valuemin={0}
                                                            aria-valuemax={totalItems}
                                                            aria-valuenow={processedItems}
                                                            data-testid={`workflow-progress-bar-${wf.runId}`}
                                                            className="h-1.5 min-w-[96px] flex-1 overflow-hidden rounded-full bg-subtle"
                                                        >
                                                            <div
                                                                style={{
                                                                    width: `${progressPercent}%`,
                                                                }}
                                                                className="h-full rounded-full bg-ai transition-all duration-300"
                                                            />
                                                        </div>
                                                        <span
                                                            data-testid={`workflow-progress-count-${wf.runId}`}
                                                            className="shrink-0 font-mono text-[12px] font-medium text-ink tabular-nums"
                                                        >
                                                            {processedItems} / {totalItems}
                                                        </span>
                                                    </div>

                                                    <span
                                                        data-testid={`workflow-progress-meta-${wf.runId}`}
                                                        className="truncate font-mono text-[11.5px] text-ink-muted tabular-nums"
                                                    >
                                                        {metaParts.join(' · ')}
                                                    </span>

                                                    {wf.canCancel && (
                                                        <Button
                                                            type="button"
                                                            variant="ghost"
                                                            size="sm"
                                                            disabled={isBusy}
                                                            data-testid={`cancel-workflow-${wf.runId}`}
                                                            onClick={() =>
                                                                void handleCancelWorkflow(wf)
                                                            }
                                                            className="h-7 shrink-0 px-2 text-[12px] text-ink-secondary hover:text-ink"
                                                        >
                                                            Cancel
                                                        </Button>
                                                    )}
                                                </div>
                                            );
                                        }

                                        return (
                                            <div
                                                key={wf.runId}
                                                data-testid={`workflow-row-${wf.runId}`}
                                                className="space-y-3 rounded-lg border border-border bg-canvas/50 p-3.5"
                                            >
                                                <div className="flex flex-wrap items-center justify-between gap-2">
                                                    <div className="flex min-w-0 items-center gap-2.5">
                                                        <AiIcon
                                                            className="h-4 w-4 shrink-0 text-ai"
                                                            strokeWidth={1.75}
                                                            aria-hidden="true"
                                                        />
                                                        <div className="min-w-0">
                                                            <div className="flex flex-wrap items-center gap-2">
                                                                <span className="truncate text-[13.5px] font-semibold text-ink">
                                                                    {wf.title}
                                                                </span>
                                                                {wf.awaitingApproval ? (
                                                                    <span className="inline-flex items-center gap-1 rounded-xs border border-warning-border bg-warning-soft px-1.5 py-0.5 text-[11px] font-medium text-draft">
                                                                        <Eye
                                                                            className="h-3 w-3"
                                                                            strokeWidth={1.75}
                                                                            aria-hidden="true"
                                                                        />
                                                                        <span>
                                                                            Awaiting approval
                                                                        </span>
                                                                    </span>
                                                                ) : (
                                                                    <span className="inline-flex items-center gap-1 rounded-xs border border-ai-border bg-ai-soft px-1.5 py-0.5 text-[11px] font-medium text-ai">
                                                                        <Loader2
                                                                            className="h-3 w-3 animate-spin"
                                                                            aria-hidden="true"
                                                                        />
                                                                        <span>Running</span>
                                                                    </span>
                                                                )}
                                                            </div>
                                                            <p className="mt-0.5 truncate font-mono text-[11.5px] text-ink-muted">
                                                                {wf.subtitle} · {wf.createdRelative}
                                                            </p>
                                                        </div>
                                                    </div>

                                                    {wf.canCancel && (
                                                        <Button
                                                            type="button"
                                                            variant="outline"
                                                            size="sm"
                                                            disabled={isBusy}
                                                            data-testid={`cancel-workflow-${wf.runId}`}
                                                            onClick={() =>
                                                                void handleCancelWorkflow(wf)
                                                            }
                                                            className="h-7 px-2.5 text-[12px]"
                                                        >
                                                            Cancel
                                                        </Button>
                                                    )}
                                                </div>

                                                {/* Progress bar */}
                                                <div className="h-1.5 w-full overflow-hidden rounded-full bg-subtle">
                                                    <div
                                                        className={cn(
                                                            'h-full rounded-full transition-all',
                                                            wf.awaitingApproval
                                                                ? 'w-2/3 bg-draft'
                                                                : 'w-1/2 animate-pulse bg-ai',
                                                        )}
                                                    />
                                                </div>

                                                {/* Durable AiEditorialTaskWorkflow inline approval cards (single or batch) */}
                                                {wf.awaitingApproval &&
                                                    wf.pendingApprovals.length > 0 && (() => {
                                                        const isMulti =
                                                            wf.pendingApprovals.length > 1;
                                                        const canBatchStage =
                                                            isMulti && wf.canApprove;
                                                        const stagedMap =
                                                            workflowStagedDecisions[wf.runId] ?? {};
                                                        const decidedCount =
                                                            wf.pendingApprovals.filter((a) =>
                                                                Boolean(stagedMap[a.id]),
                                                            ).length;
                                                        const allDecided =
                                                            canBatchStage &&
                                                            decidedCount ===
                                                                wf.pendingApprovals.length;
                                                        const remainingToApprove =
                                                            wf.pendingApprovals.length -
                                                            decidedCount;
                                                        const batchSubmitLabel = isBusy
                                                            ? 'Submitting…'
                                                            : allDecided
                                                              ? `Submit all (${wf.pendingApprovals.length})`
                                                              : decidedCount > 0
                                                                ? `Submit (${decidedCount} decided, ${remainingToApprove} approve)`
                                                                : `Approve all (${wf.pendingApprovals.length})`;
                                                        return (
                                                            <div className="space-y-2.5 pt-1">
                                                                {wf.pendingApprovals.map(
                                                                    (approval) => (
                                                                        <AiApprovalCard
                                                                            key={approval.id}
                                                                            approval={approval}
                                                                            busy={
                                                                                isBusy ||
                                                                                (!wf.canApprove &&
                                                                                    !wf.canReject)
                                                                            }
                                                                            canApprove={
                                                                                wf.canApprove
                                                                            }
                                                                            batchMode={
                                                                                canBatchStage
                                                                            }
                                                                            stagedDecision={
                                                                                canBatchStage
                                                                                    ? (stagedMap[
                                                                                          approval
                                                                                              .id
                                                                                      ] ?? null)
                                                                                    : null
                                                                            }
                                                                            onDecide={(
                                                                                callId,
                                                                                decision,
                                                                            ) =>
                                                                                handleDecideWorkflowApproval(
                                                                                    wf,
                                                                                    callId,
                                                                                    decision,
                                                                                )
                                                                            }
                                                                        />
                                                                    ),
                                                                )}
                                                                {isMulti && (
                                                                    <div
                                                                        data-testid={`workflow-batch-bar-${wf.runId}`}
                                                                        className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-ai-border bg-ai-soft/40 px-3 py-2"
                                                                    >
                                                                        <span className="text-[12px] font-medium text-ink">
                                                                            {wf.canApprove
                                                                                ? `${wf.pendingApprovals.length} pending calls · ${decidedCount}/${wf.pendingApprovals.length} decided`
                                                                                : `${wf.pendingApprovals.length} pending calls · Only the task owner can approve`}
                                                                        </span>
                                                                        <div className="flex items-center gap-1.5">
                                                                            {wf.canApprove && (
                                                                                <Button
                                                                                    type="button"
                                                                                    size="sm"
                                                                                    disabled={
                                                                                        isBusy
                                                                                    }
                                                                                    data-testid={`workflow-batch-submit-${wf.runId}`}
                                                                                    onClick={() => {
                                                                                        const byId: Record<
                                                                                            string,
                                                                                            AiApprovalDecisionPayload
                                                                                        > = {};
                                                                                        for (const a of wf.pendingApprovals) {
                                                                                            byId[
                                                                                                a.id
                                                                                            ] =
                                                                                                stagedMap[
                                                                                                    a
                                                                                                        .id
                                                                                                ] ?? {
                                                                                                    action: 'approve',
                                                                                                };
                                                                                        }
                                                                                        void submitWorkflowDecisions(
                                                                                            wf,
                                                                                            byId,
                                                                                        );
                                                                                    }}
                                                                                    className="h-7 px-2.5 text-[12px]"
                                                                                >
                                                                                    {
                                                                                        batchSubmitLabel
                                                                                    }
                                                                                </Button>
                                                                            )}
                                                                            {wf.canReject && (
                                                                                <Button
                                                                                    type="button"
                                                                                    variant="outline"
                                                                                    size="sm"
                                                                                    disabled={
                                                                                        isBusy
                                                                                    }
                                                                                    data-testid={`workflow-batch-reject-${wf.runId}`}
                                                                                    onClick={() => {
                                                                                        const byId: Record<
                                                                                            string,
                                                                                            AiApprovalDecisionPayload
                                                                                        > = {};
                                                                                        for (const a of wf.pendingApprovals) {
                                                                                            byId[
                                                                                                a.id
                                                                                            ] = {
                                                                                                action: 'reject',
                                                                                            };
                                                                                        }
                                                                                        void submitWorkflowDecisions(
                                                                                            wf,
                                                                                            byId,
                                                                                        );
                                                                                    }}
                                                                                    className="h-7 border-danger-border px-2.5 text-[12px] text-danger hover:bg-danger-soft hover:text-danger"
                                                                                >
                                                                                    Reject all
                                                                                </Button>
                                                                            )}
                                                                        </div>
                                                                    </div>
                                                                )}
                                                            </div>
                                                        );
                                                    })()}
                                            </div>
                                        );
                                    })}
                                </div>
                            )}

                            {/* Compact single-line recent completed/stopped workflow rows */}
                            {recentCompletedWorkflows.length > 0 && (
                                <div className="divide-y divide-border-row border-t border-border pt-1.5">
                                    {recentCompletedWorkflows.map((wf) => (
                                        <div
                                            key={wf.runId}
                                            data-testid={`workflow-recent-${wf.runId}`}
                                            data-workflow-status={wf.status}
                                            className="flex flex-wrap items-center justify-between gap-2 py-1.5 text-[12px] text-ink-muted"
                                        >
                                            <div className="flex min-w-0 items-center gap-2">
                                                {wf.status === 'completed' ? (
                                                    <CheckCircle2
                                                        data-testid={`workflow-status-completed-${wf.runId}`}
                                                        className="h-3.5 w-3.5 shrink-0 text-published"
                                                        strokeWidth={1.75}
                                                        aria-label="Completed"
                                                    />
                                                ) : (
                                                    <XCircle
                                                        data-testid={`workflow-status-failed-${wf.runId}`}
                                                        className="h-3.5 w-3.5 shrink-0 text-danger"
                                                        strokeWidth={1.75}
                                                        aria-label="Failed"
                                                    />
                                                )}
                                                <span className="truncate font-medium text-ink-secondary">
                                                    {wf.title}
                                                </span>
                                                <span className="truncate font-mono text-[11px]">
                                                    {wf.subtitle}
                                                </span>
                                            </div>
                                            <span className="shrink-0 font-mono text-[11px] tabular-nums">
                                                {wf.createdRelative}
                                            </span>
                                        </div>
                                    ))}
                                </div>
                            )}
                        </section>
                    )}

                    {/* Workspace Tab Strip (`frame:vwfyyoovh6`, `frame:tkjr7j60pm`, `frame:yldnzt3nrn`) */}
                    <div
                        role="tablist"
                        aria-label="AI and MCP Inbox sections"
                        className="flex items-center gap-1 overflow-x-auto border-b border-border"
                    >
                        {tabs.map((tab, idx) => {
                            const active = activeTab === tab.id;
                            return (
                                <button
                                    key={tab.id}
                                    ref={(el) => {
                                        tabRefs.current[idx] = el;
                                    }}
                                    id={`inbox-tab-${tab.id}`}
                                    type="button"
                                    role="tab"
                                    tabIndex={active ? 0 : -1}
                                    aria-selected={active}
                                    aria-controls={`inbox-panel-${tab.id}`}
                                    data-testid={`inbox-tab-${tab.id}`}
                                    onClick={() => setActiveTab(tab.id)}
                                    onKeyDown={(e) => {
                                        if (e.key === 'ArrowRight' || e.key === 'ArrowLeft') {
                                            e.preventDefault();
                                            const delta = e.key === 'ArrowRight' ? 1 : -1;
                                            const nextIdx = (idx + delta + tabs.length) % tabs.length;
                                            setActiveTab(tabs[nextIdx].id);
                                            tabRefs.current[nextIdx]?.focus();
                                        }
                                    }}
                                    className={cn(
                                        'relative inline-flex items-center gap-1.5 whitespace-nowrap px-3.5 py-2.5 text-[13px] transition-colors cursor-pointer',
                                        active
                                            ? 'font-semibold text-ink after:absolute after:inset-x-0 after:bottom-0 after:h-[2px] after:bg-signal'
                                            : 'font-medium text-ink-secondary hover:text-ink',
                                    )}
                                >
                                    <span>{tab.label}</span>
                                    {typeof tab.count === 'number' && tab.count > 0 && (
                                        <span className="rounded-full bg-subtle px-1.5 py-0.25 font-mono text-[11px] font-medium text-ink-secondary tabular-nums">
                                            {tab.count}
                                        </span>
                                    )}
                                </button>
                            );
                        })}
                    </div>

                    {/* TAB 1: Unified Activity Log with Source Filter (`frame:yldnzt3nrn`) */}
                    {activeTab === 'activity' && (
                        <section
                            id="inbox-panel-activity"
                            role="tabpanel"
                            aria-labelledby="inbox-tab-activity"
                            data-testid="inbox-activity-panel"
                            className="space-y-4"
                        >
                            {/* Segmented Source Filter + Outcome Pills (`frame:yldnzt3nrn`) */}
                            <div className="flex flex-wrap items-center justify-between gap-3">
                                <div
                                    role="group"
                                    aria-label="Filter activity by source"
                                    className="inline-flex items-center rounded-md border border-border bg-subtle p-0.5 text-[12.5px]"
                                >
                                    {(
                                        [
                                            {
                                                key: 'all',
                                                label: 'All',
                                                count: sourceCounts.all,
                                            },
                                            {
                                                key: 'mcp',
                                                label: 'MCP Agents',
                                                count: sourceCounts.mcp,
                                            },
                                            {
                                                key: 'builtin_ai',
                                                label: 'Built-in AI',
                                                count: sourceCounts.builtin,
                                            },
                                        ] as const
                                    ).map((opt) => {
                                        const active = sourceFilter === opt.key;
                                        return (
                                            <button
                                                key={opt.key}
                                                type="button"
                                                aria-pressed={active}
                                                data-testid={`source-filter-${opt.key}`}
                                                onClick={() => setSourceFilter(opt.key)}
                                                className={cn(
                                                    'inline-flex items-center gap-1.5 rounded-[5px] px-3 py-1 transition-colors cursor-pointer',
                                                    active
                                                        ? 'bg-surface font-semibold text-ink shadow-xs'
                                                        : 'font-medium text-ink-secondary hover:text-ink',
                                                )}
                                            >
                                                {opt.key === 'builtin_ai' && (
                                                    <AiIcon
                                                        className="h-3.5 w-3.5 text-ai"
                                                        strokeWidth={1.75}
                                                        aria-hidden="true"
                                                    />
                                                )}
                                                {opt.key === 'mcp' && (
                                                    <Terminal
                                                        className="h-3.5 w-3.5 text-ink-muted"
                                                        strokeWidth={1.75}
                                                        aria-hidden="true"
                                                    />
                                                )}
                                                <span>{opt.label}</span>
                                                <span className="font-mono text-[11px] text-ink-muted tabular-nums">
                                                    · {opt.count}
                                                </span>
                                            </button>
                                        );
                                    })}
                                </div>

                                <div
                                    role="group"
                                    aria-label="Filter activity by status"
                                    className="inline-flex items-center rounded-md border border-border bg-subtle p-0.5 text-[12px]"
                                >
                                    {(
                                        [
                                            { key: 'all', label: 'All statuses' },
                                            { key: 'held', label: 'In review' },
                                            { key: 'failed', label: 'Failed' },
                                        ] as const
                                    ).map((st) => (
                                        <button
                                            key={st.key}
                                            type="button"
                                            aria-pressed={filter === st.key}
                                            onClick={() => setFilter(st.key)}
                                            className={cn(
                                                'rounded-[4px] px-2.5 py-1 font-medium transition-colors cursor-pointer',
                                                filter === st.key
                                                    ? 'bg-surface text-ink shadow-xs'
                                                    : 'text-ink-muted hover:text-ink',
                                            )}
                                        >
                                            {st.label}
                                        </button>
                                    ))}
                                </div>
                            </div>

                            {/* 6-Column Activity Table (`frame:yldnzt3nrn`) */}
                            <div className="overflow-hidden rounded-xl border border-border bg-surface">
                                {filteredActivity.length === 0 ? (
                                    <div
                                        className="px-6 py-12 text-center"
                                        data-testid="activity-table-empty"
                                    >
                                        <p className="text-[13.5px] font-medium text-ink">
                                            No matching activity
                                        </p>
                                        <p className="mt-1 text-[12.5px] text-ink-muted">
                                            MCP tool calls and Built-in AI runs appear here in real
                                            time.
                                        </p>
                                    </div>
                                ) : (
                                    <div className="overflow-x-auto">
                                        <table
                                            className="w-full border-collapse text-left text-[13px]"
                                            data-testid="inbox-activity-table"
                                        >
                                            <thead>
                                                <tr className="border-b border-border bg-subtle/40 text-[10.5px] font-semibold uppercase tracking-[0.06em] text-ink-muted">
                                                    <th className="px-4 py-2.5">Source</th>
                                                    <th className="px-4 py-2.5">Activity</th>
                                                    <th className="px-4 py-2.5">Status</th>
                                                    <th className="px-4 py-2.5">Started by</th>
                                                    <th className="px-4 py-2.5">
                                                        Duration or usage
                                                    </th>
                                                    <th className="px-4 py-2.5 text-right">Time</th>
                                                </tr>
                                            </thead>
                                            <tbody className="divide-y divide-border-row">
                                                {filteredActivity.map((row) => {
                                                    const src = resolveRowSource(row);
                                                    const isBuiltin = src === 'builtin_ai';
                                                    const rowClickable =
                                                        row.linkedReviewId !== null;
                                                    return (
                                                        <tr
                                                            key={row.id}
                                                            data-testid={`activity-row-${row.id}`}
                                                            onClick={
                                                                rowClickable
                                                                    ? () => {
                                                                          setSelectedReviewId(
                                                                              row.linkedReviewId!,
                                                                          );
                                                                          setActiveTab('drafts');
                                                                      }
                                                                    : undefined
                                                            }
                                                            className={cn(
                                                                'transition-colors',
                                                                rowClickable
                                                                    ? 'cursor-pointer hover:bg-interactive-hover'
                                                                    : 'hover:bg-subtle/25',
                                                            )}
                                                        >
                                                            <td className="px-4 py-3 align-middle whitespace-nowrap">
                                                                {isBuiltin ? (
                                                                    <span className="inline-flex items-center gap-1.5 rounded-xs border border-ai-border bg-ai-soft px-2 py-0.5 text-[11.5px] font-medium text-ai">
                                                                        <AiIcon
                                                                            className="h-3 w-3"
                                                                            strokeWidth={1.75}
                                                                            aria-hidden="true"
                                                                        />
                                                                        <span>Built-in AI</span>
                                                                    </span>
                                                                ) : (
                                                                    <span className="inline-flex items-center gap-1.5 rounded-xs border border-border bg-subtle px-2 py-0.5 text-[11.5px] font-medium text-ink-secondary">
                                                                        <Terminal
                                                                            className="h-3 w-3"
                                                                            strokeWidth={1.75}
                                                                            aria-hidden="true"
                                                                        />
                                                                        <span>MCP agent</span>
                                                                    </span>
                                                                )}
                                                            </td>
                                                            <td className="px-4 py-3 align-middle max-w-[360px]">
                                                                {rowClickable ? (
                                                                    <button
                                                                        type="button"
                                                                        data-testid={`activity-row-action-${row.id}`}
                                                                        aria-label={`Review ${row.toolName}: ${row.subtitle || row.targetPath || row.summary}`}
                                                                        onClick={(e) => {
                                                                            e.stopPropagation();
                                                                            setSelectedReviewId(
                                                                                row.linkedReviewId!,
                                                                            );
                                                                            setActiveTab('drafts');
                                                                        }}
                                                                        className="block w-full rounded-sm text-left cursor-pointer focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-border-focus"
                                                                    >
                                                                        <span
                                                                            className={cn(
                                                                                'block truncate text-[13px] font-medium text-ink',
                                                                                !isBuiltin &&
                                                                                    'font-mono',
                                                                            )}
                                                                        >
                                                                            {row.toolName}
                                                                        </span>
                                                                        <span className="block truncate text-[12px] text-ink-muted">
                                                                            {row.subtitle ||
                                                                                row.targetPath ||
                                                                                row.summary}
                                                                        </span>
                                                                    </button>
                                                                ) : (
                                                                    <>
                                                                        <div
                                                                            className={cn(
                                                                                'truncate text-[13px] font-medium text-ink',
                                                                                !isBuiltin &&
                                                                                    'font-mono',
                                                                            )}
                                                                        >
                                                                            {row.toolName}
                                                                        </div>
                                                                        <div className="truncate text-[12px] text-ink-muted">
                                                                            {row.subtitle ||
                                                                                row.targetPath ||
                                                                                row.summary}
                                                                        </div>
                                                                    </>
                                                                )}
                                                            </td>
                                                            <td className="px-4 py-3 align-middle whitespace-nowrap">
                                                                <span
                                                                    className={cn(
                                                                        'inline-flex items-center gap-1 rounded-xs border px-2 py-0.5 text-[11.5px] font-medium',
                                                                        row.statusKind === 'held'
                                                                            ? 'border-warning-border bg-warning-soft text-draft'
                                                                            : row.statusKind ===
                                                                                'failed'
                                                                              ? 'border-danger-border bg-danger-soft text-danger'
                                                                              : 'border-published/25 bg-published-soft text-published',
                                                                    )}
                                                                >
                                                                    {row.statusKind === 'held' ? (
                                                                        <Eye
                                                                            className="h-3 w-3"
                                                                            strokeWidth={1.75}
                                                                            aria-hidden="true"
                                                                        />
                                                                    ) : row.statusKind ===
                                                                      'failed' ? (
                                                                        <XCircle
                                                                            className="h-3 w-3"
                                                                            strokeWidth={1.75}
                                                                            aria-hidden="true"
                                                                        />
                                                                    ) : (
                                                                        <CheckCircle2
                                                                            className="h-3 w-3"
                                                                            strokeWidth={1.75}
                                                                            aria-hidden="true"
                                                                        />
                                                                    )}
                                                                    <span>{row.statusLabel}</span>
                                                                </span>
                                                            </td>
                                                            <td className="px-4 py-3 align-middle text-[12.5px] text-ink-secondary whitespace-nowrap">
                                                                {isBuiltin
                                                                    ? row.actorLabel
                                                                    : row.transportBadge}
                                                            </td>
                                                            <td className="px-4 py-3 align-middle font-mono text-[12px] text-ink-secondary tabular-nums whitespace-nowrap">
                                                                {row.usageLabel
                                                                    ? row.usageLabel
                                                                    : row.durationMs !== null
                                                                      ? `${row.durationMs} ms`
                                                                      : '—'}
                                                            </td>
                                                            <td
                                                                className="px-4 py-3 align-middle text-right font-mono text-[11.5px] text-ink-muted tabular-nums whitespace-nowrap"
                                                                title={row.createdAt}
                                                            >
                                                                {row.createdRelative}
                                                            </td>
                                                        </tr>
                                                    );
                                                })}
                                            </tbody>
                                        </table>
                                    </div>
                                )}
                            </div>
                        </section>
                    )}

                    {/* TAB 2: Drafts & Translations Split Diff Review (`frame:1f1inwko08`) */}
                    {activeTab === 'drafts' && (
                        <div
                            id="inbox-panel-drafts"
                            role="tabpanel"
                            aria-labelledby="inbox-tab-drafts"
                            className="grid items-start gap-5 lg:grid-cols-[minmax(330px,420px)_minmax(0,1fr)]"
                        >
                            {/* Left Column: Real-Time Activity Timeline + Pending Queue */}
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
                                                                        ? 'text-draft'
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

                                {/* Pending Draft Queue Selector */}
                                {pendingReviews.length > 0 && (
                                    <div className="border-b border-border bg-subtle/35 px-4 py-2.5">
                                        <div className="mb-1.5 flex items-center justify-between text-[10.5px] font-semibold uppercase tracking-[0.06em] text-ink-muted">
                                            <span>Pending approval queue</span>
                                            <span className="tabular-nums text-draft">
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
                                                                    ? 'border-signal-strong bg-row-selected font-medium text-ink'
                                                                    : 'border-transparent bg-surface text-ink-secondary hover:border-border hover:text-ink',
                                                            )}
                                                        >
                                                            <span className="flex min-w-0 items-center gap-2">
                                                                <AiIcon className="h-3.5 w-3.5 shrink-0 text-ai" />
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
                                                            selectedReview?.id ===
                                                                item.linkedReviewId;
                                                        const clickable =
                                                            item.linkedReviewId !== null;
                                                        const isBuiltin =
                                                            resolveRowSource(item) === 'builtin_ai';
                                                        const itemBody = (
                                                            <span className="flex items-start gap-2.5">
                                                                <span
                                                                    className={cn(
                                                                        'mt-1.5 h-2 w-2 shrink-0 rounded-full',
                                                                        item.statusKind === 'held'
                                                                            ? 'bg-draft'
                                                                            : item.statusKind ===
                                                                                'failed'
                                                                              ? 'border-[1.5px] border-danger bg-transparent'
                                                                              : 'border-[1.5px] border-published bg-transparent',
                                                                    )}
                                                                    aria-hidden="true"
                                                                />
                                                                <span className="block min-w-0 flex-1 space-y-1.5">
                                                                    <span className="flex items-center justify-between gap-2">
                                                                        <code className="truncate font-mono text-[13px] font-semibold text-ink">
                                                                            {item.toolName}
                                                                        </code>
                                                                        <span
                                                                            className="shrink-0 font-mono text-[11px] text-ink-muted tabular-nums"
                                                                            title={item.createdAt}
                                                                        >
                                                                            {item.createdTimeLabel}
                                                                        </span>
                                                                    </span>

                                                                    <span
                                                                        className="block truncate text-[12px] text-ink-secondary"
                                                                        title={
                                                                            item.subtitle ||
                                                                            item.targetPath ||
                                                                            item.summary
                                                                        }
                                                                    >
                                                                        {item.subtitle ||
                                                                            item.targetPath ||
                                                                            item.summary}
                                                                    </span>

                                                                    <span className="flex flex-wrap items-center justify-between gap-2 pt-0.5">
                                                                        <span className="flex flex-wrap items-center gap-1.5">
                                                                            <span
                                                                                className={cn(
                                                                                    'inline-flex items-center gap-1 rounded-xs border px-1.5 py-0.5 text-[11px] font-medium',
                                                                                    item.statusKind ===
                                                                                        'held'
                                                                                        ? 'border-warning-border bg-warning-soft text-draft'
                                                                                        : item.statusKind ===
                                                                                            'failed'
                                                                                          ? 'border-danger-border bg-danger-soft text-danger'
                                                                                          : 'border-published/25 bg-published-soft text-published',
                                                                                )}
                                                                            >
                                                                                {item.statusKind ===
                                                                                'held' ? (
                                                                                    <Eye className="h-3 w-3" />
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

                                                                            <span
                                                                                className={cn(
                                                                                    'inline-flex items-center gap-1 rounded-xs border px-1.5 py-0.5 font-mono text-[11px]',
                                                                                    isBuiltin
                                                                                        ? 'border-ai-border bg-ai-soft text-ai'
                                                                                        : 'border-border bg-subtle text-ink-secondary',
                                                                                )}
                                                                            >
                                                                                {isBuiltin
                                                                                    ? 'Built-in AI'
                                                                                    : item.transportBadge}
                                                                            </span>
                                                                        </span>

                                                                        {item.usageLabel ? (
                                                                            <span className="font-mono text-[11px] text-ink-muted tabular-nums">
                                                                                {item.usageLabel}
                                                                            </span>
                                                                        ) : (
                                                                            item.durationMs !==
                                                                                null && (
                                                                                <span className="font-mono text-[11px] text-ink-muted tabular-nums">
                                                                                    {
                                                                                        item.durationMs
                                                                                    }{' '}
                                                                                    ms
                                                                                </span>
                                                                            )
                                                                        )}
                                                                    </span>
                                                                </span>
                                                            </span>
                                                        );
                                                        return (
                                                            <li
                                                                key={item.id}
                                                                data-testid={`mcp-activity-item-${item.id}`}
                                                                className={cn(
                                                                    'relative',
                                                                    !clickable &&
                                                                        'px-4 py-3 transition-colors',
                                                                    isSelectedReview &&
                                                                        'bg-row-selected',
                                                                )}
                                                            >
                                                                {isSelectedReview && (
                                                                    <span
                                                                        className="pointer-events-none absolute inset-y-1 left-0 w-[3px] rounded-r-[3px] bg-signal"
                                                                        aria-hidden="true"
                                                                    />
                                                                )}
                                                                {clickable ? (
                                                                    <button
                                                                        type="button"
                                                                        data-testid={`mcp-activity-action-${item.id}`}
                                                                        aria-label={`Inspect review for ${item.toolName}: ${item.subtitle || item.targetPath || item.summary}`}
                                                                        aria-pressed={
                                                                            isSelectedReview
                                                                        }
                                                                        onClick={() => {
                                                                            setSelectedReviewId(
                                                                                item.linkedReviewId!,
                                                                            );
                                                                            setActionError(null);
                                                                        }}
                                                                        className="block w-full px-4 py-3 text-left transition-colors cursor-pointer hover:bg-interactive-hover focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-border-focus"
                                                                    >
                                                                        {itemBody}
                                                                    </button>
                                                                ) : (
                                                                    itemBody
                                                                )}
                                                            </li>
                                                        );
                                                    })}
                                                </ul>
                                            </div>
                                        ))
                                    )}
                                </div>
                            </section>

                            {/* Right Column: Selected Draft Diff & Approval Actions */}
                            {selectedReview ? (
                                <section
                                    className="overflow-hidden rounded-xl border border-border bg-surface"
                                    data-testid="ai-review-detail"
                                >
                                    <div className="space-y-4 p-5">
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
                                                        <AiIcon className="h-3.5 w-3.5" />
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

                                        {/* AI Violet Policy Banner */}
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

                                        {selectedReview.entryExists ? (
                                            <FieldDiffViewer
                                                fields={diffDescriptors}
                                                leftLabel={
                                                    selectedReview.isNewEntry
                                                        ? 'NEW ENTRY'
                                                        : 'CURRENT'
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

                                    <div className="flex flex-wrap items-center justify-between gap-3 border-t border-border bg-surface px-5 py-3.5">
                                        <div className="flex flex-wrap items-center gap-2.5">
                                            {selectedReview.status === 'in_review' && (
                                                <Button
                                                    type="button"
                                                    size="sm"
                                                    disabled={
                                                        !selectedReview.canApprove ||
                                                        approvingId !== null ||
                                                        rejecting
                                                    }
                                                    onClick={() =>
                                                        void handleApprove(selectedReview)
                                                    }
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
                                                disabled={
                                                    !selectedReview.canReject ||
                                                    approvingId !== null ||
                                                    rejecting
                                                }
                                                onClick={() => {
                                                    setRejectBacklinks(null);
                                                    setRejectReason('');
                                                    setRejectTarget(selectedReview);
                                                }}
                                                data-testid="btn-reject-review"
                                                className="h-9 gap-1.5 px-3 text-[13px] text-danger hover:bg-danger-soft hover:text-danger"
                                            >
                                                <Trash2
                                                    className="h-3.5 w-3.5"
                                                    strokeWidth={1.75}
                                                />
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
                                        <AiIcon className="h-5 w-5" strokeWidth={1.75} />
                                    </span>
                                    <h2 className="mt-4 text-[16px] font-semibold text-ink">
                                        Inbox is clear
                                    </h2>
                                    <p className="mt-1.5 max-w-md text-[13px] leading-relaxed text-ink-secondary">
                                        No AI-authored drafts are waiting for approval. When an MCP
                                        agent or built-in AI workflow proposes a draft under
                                        Draft-only policy, it will appear here with a field-by-field
                                        diff.
                                    </p>
                                </section>
                            )}
                        </div>
                    )}

                    {/* TAB 3: Alt-Text Proposals Review (`frame:vwfyyoovh6`) */}
                    {activeTab === 'alt-text' && (
                        <section
                            id="inbox-panel-alt-text"
                            role="tabpanel"
                            aria-labelledby="inbox-tab-alt-text"
                            data-testid="inbox-alt-text-panel"
                            className="space-y-4"
                        >
                            {altTextProposals.length === 0 ? (
                                <div
                                    className="flex flex-col items-center justify-center rounded-xl border border-border bg-surface px-8 py-16 text-center"
                                    data-testid="alt-proposals-empty"
                                >
                                    <span className="grid h-11 w-11 place-items-center rounded-full bg-subtle text-ink-muted">
                                        <ImageIcon className="h-5 w-5" strokeWidth={1.75} />
                                    </span>
                                    <h2 className="mt-4 text-[16px] font-semibold text-ink">
                                        No pending alt-text proposals
                                    </h2>
                                    <p className="mt-1.5 max-w-md text-[13px] text-ink-secondary">
                                        Run &ldquo;Generate alt text&rdquo; from the Assets library
                                        to stage accessible alt-text suggestions here before writing{' '}
                                        <code className="font-mono">.meta/*.yaml</code> sidecars.
                                    </p>
                                </div>
                            ) : (
                                <>
                                    <div className="flex flex-wrap items-center justify-between gap-3">
                                        <p className="text-[13px] text-ink-secondary">
                                            {altTextProposals.length} proposed alt-text{' '}
                                            {altTextProposals.length === 1 ? 'update' : 'updates'}{' '}
                                            awaiting review · sidecar{' '}
                                            <code className="font-mono text-[12px] text-ink">
                                                .meta/*.yaml
                                            </code>{' '}
                                            files untouched until approved
                                        </p>
                                        {bulkEligibleAltProposals.some((p) => p.canDecide) && (
                                            <Button
                                                type="button"
                                                size="sm"
                                                disabled={anyAltActionBusy}
                                                data-testid="btn-approve-all-alt"
                                                onClick={() => void handleApproveAllAlt()}
                                                className="h-8 gap-1.5 text-[12.5px]"
                                            >
                                                {approvingAllAlt ? (
                                                    <Loader2 className="h-3.5 w-3.5 animate-spin" />
                                                ) : (
                                                    <Check className="h-3.5 w-3.5" strokeWidth={2} />
                                                )}
                                                <span>
                                                    Approve all ({bulkEligibleAltProposals.length})
                                                </span>
                                            </Button>
                                        )}
                                    </div>

                                    <div className="space-y-3">
                                        {altTextProposals.map((proposal) => {
                                            const draftVal =
                                                altDrafts[proposal.id] ?? proposal.proposedAlt;
                                            const busy = busyProposalId === proposal.id;
                                            const hasNonAlt = proposalHasNonAltChanges(proposal);
                                            const hasProposedAlt =
                                                proposal.hasProposedAlt ??
                                                proposal.proposedAlt.trim().length > 0;
                                            const canApproveEmptyAlt = Boolean(
                                                proposal.clearAlt ||
                                                    (!hasProposedAlt && hasNonAlt),
                                            );
                                            const isMcp = proposal.source === 'mcp';
                                            return (
                                                <div
                                                    key={proposal.id}
                                                    data-testid={`alt-proposal-card-${proposal.id}`}
                                                    className="flex flex-col gap-3 rounded-xl border border-border bg-surface p-4 sm:flex-row sm:items-start"
                                                >
                                                    {/* 64×48 Thumbnail */}
                                                    <div className="h-12 w-16 shrink-0 overflow-hidden rounded-md border border-border bg-subtle">
                                                        {proposal.thumbUrl ? (
                                                            <img
                                                                src={proposal.thumbUrl}
                                                                alt=""
                                                                className="h-full w-full object-cover"
                                                            />
                                                        ) : (
                                                            <div className="grid h-full w-full place-items-center text-ink-muted">
                                                                <ImageIcon className="h-4 w-4" />
                                                            </div>
                                                        )}
                                                    </div>

                                                    {/* Metadata + Inline Editable Alt Input */}
                                                    <div className="min-w-0 flex-1 space-y-2">
                                                        <div className="flex flex-wrap items-center gap-2">
                                                            <code className="truncate font-mono text-[13px] font-semibold text-ink">
                                                                {proposal.filename}
                                                            </code>
                                                            <span
                                                                className={cn(
                                                                    'inline-flex items-center gap-1 rounded-xs border px-1.5 py-0.5 text-[10.5px] font-medium',
                                                                    isMcp
                                                                        ? 'border-border bg-subtle text-ink-secondary'
                                                                        : 'border-ai-border bg-ai-soft text-ai',
                                                                )}
                                                            >
                                                                {isMcp ? (
                                                                    <Terminal
                                                                        className="h-2.5 w-2.5"
                                                                        strokeWidth={1.75}
                                                                        aria-hidden="true"
                                                                    />
                                                                ) : (
                                                                    <AiIcon
                                                                        className="h-2.5 w-2.5"
                                                                        strokeWidth={1.75}
                                                                        aria-hidden="true"
                                                                    />
                                                                )}
                                                                <span>
                                                                    {isMcp
                                                                        ? 'MCP proposal'
                                                                        : 'AI proposal'}
                                                                </span>
                                                            </span>
                                                            {proposal.dimensions && (
                                                                <span className="font-mono text-[11px] text-ink-muted tabular-nums">
                                                                    {proposal.dimensions}
                                                                </span>
                                                            )}
                                                            <span className="text-[11.5px] text-ink-muted">
                                                                · Used in {proposal.backlinkCount}{' '}
                                                                {proposal.backlinkCount === 1
                                                                    ? 'entry'
                                                                    : 'entries'}
                                                            </span>
                                                        </div>

                                                        <Input
                                                            aria-label={`Proposed alt text for ${proposal.filename}`}
                                                            data-testid={`alt-proposal-input-${proposal.id}`}
                                                            value={draftVal}
                                                            placeholder={
                                                                proposal.clearAlt
                                                                    ? 'Alt text will be cleared on approval (or enter replacement)'
                                                                    : proposal.proposedAltBySite &&
                                                                        Object.keys(
                                                                            proposal.proposedAltBySite,
                                                                        ).length > 0
                                                                      ? 'Leave blank to apply localized alt map (or enter plain override)'
                                                                      : !hasProposedAlt && hasNonAlt
                                                                        ? 'Leave blank to keep existing alt text'
                                                                        : undefined
                                                            }
                                                            disabled={
                                                                !proposal.canDecide ||
                                                                anyAltActionBusy
                                                            }
                                                            onChange={(e) =>
                                                                setAltDrafts((prev) => ({
                                                                    ...prev,
                                                                    [proposal.id]: e.target.value,
                                                                }))
                                                            }
                                                            className="h-9 text-[13px]"
                                                        />

                                                        {hasNonAlt && (
                                                            <div
                                                                data-testid={`alt-proposal-changes-${proposal.id}`}
                                                                className="flex flex-wrap items-center gap-1.5 text-[11.5px]"
                                                            >
                                                                {proposal.clearAlt && (
                                                                    <span className="inline-flex items-center rounded-xs border border-danger-border bg-danger-soft px-1.5 py-0.5 font-medium text-danger">
                                                                        Clears alt text
                                                                    </span>
                                                                )}
                                                                {proposal.proposedSite && (
                                                                    <span className="inline-flex items-center rounded-xs border border-border bg-subtle px-1.5 py-0.5 font-mono text-ink-secondary">
                                                                        Site: {proposal.proposedSite}
                                                                    </span>
                                                                )}
                                                                {proposal.proposedAltBySite &&
                                                                    Object.entries(
                                                                        proposal.proposedAltBySite,
                                                                    ).map(([siteKey, altVal]) => (
                                                                        <span
                                                                            key={siteKey}
                                                                            className="inline-flex max-w-full items-center truncate rounded-xs border border-border bg-subtle px-1.5 py-0.5 text-ink-secondary"
                                                                        >
                                                                            Alt ({siteKey}):{' '}
                                                                            {altVal}
                                                                        </span>
                                                                    ))}
                                                                {proposal.proposedCaption && (
                                                                    <span className="inline-flex max-w-full items-center truncate rounded-xs border border-border bg-subtle px-1.5 py-0.5 text-ink-secondary">
                                                                        Caption:{' '}
                                                                        {proposal.proposedCaption}
                                                                    </span>
                                                                )}
                                                                {proposal.clearCaption && (
                                                                    <span className="inline-flex items-center rounded-xs border border-danger-border bg-danger-soft px-1.5 py-0.5 font-medium text-danger">
                                                                        Clears caption
                                                                    </span>
                                                                )}
                                                                {proposal.proposedCredit && (
                                                                    <span className="inline-flex max-w-full items-center truncate rounded-xs border border-border bg-subtle px-1.5 py-0.5 text-ink-secondary">
                                                                        Credit:{' '}
                                                                        {proposal.proposedCredit}
                                                                    </span>
                                                                )}
                                                                {proposal.clearCredit && (
                                                                    <span className="inline-flex items-center rounded-xs border border-danger-border bg-danger-soft px-1.5 py-0.5 font-medium text-danger">
                                                                        Clears credit
                                                                    </span>
                                                                )}
                                                                {proposal.proposedFocalPoint && (
                                                                    <span className="inline-flex items-center rounded-xs border border-border bg-subtle px-1.5 py-0.5 font-mono text-ink-secondary tabular-nums">
                                                                        Focal point:{' '}
                                                                        {Math.round(
                                                                            proposal
                                                                                .proposedFocalPoint[0] *
                                                                                100,
                                                                        )}
                                                                        %,{' '}
                                                                        {Math.round(
                                                                            proposal
                                                                                .proposedFocalPoint[1] *
                                                                                100,
                                                                        )}
                                                                        %
                                                                    </span>
                                                                )}
                                                            </div>
                                                        )}
                                                    </div>

                                                    {/* Approve / Reject Controls */}
                                                    <div className="flex shrink-0 items-center gap-2 sm:pt-6">
                                                        <Button
                                                            type="button"
                                                            size="sm"
                                                            disabled={
                                                                !proposal.canDecide ||
                                                                anyAltActionBusy ||
                                                                (!draftVal.trim() &&
                                                                    !canApproveEmptyAlt)
                                                            }
                                                            data-testid={`approve-alt-${proposal.id}`}
                                                            onClick={() =>
                                                                void handleApproveAltProposal(
                                                                    proposal,
                                                                )
                                                            }
                                                            className="h-8 gap-1 px-3 text-[12.5px]"
                                                        >
                                                            {busy ? (
                                                                <Loader2 className="h-3.5 w-3.5 animate-spin" />
                                                            ) : (
                                                                <Check
                                                                    className="h-3.5 w-3.5"
                                                                    strokeWidth={2}
                                                                />
                                                            )}
                                                            <span>Approve</span>
                                                        </Button>
                                                        <Button
                                                            type="button"
                                                            variant="outline"
                                                            size="sm"
                                                            disabled={
                                                                !proposal.canDecide ||
                                                                anyAltActionBusy
                                                            }
                                                            data-testid={`reject-alt-${proposal.id}`}
                                                            onClick={() =>
                                                                void handleRejectProposal(
                                                                    proposal.id,
                                                                    proposal.rejectUrl,
                                                                    `alt text for ${proposal.filename}`,
                                                                )
                                                            }
                                                            className="h-8 border-danger-border px-2.5 text-[12.5px] text-danger hover:bg-danger-soft hover:text-danger"
                                                        >
                                                            Reject
                                                        </Button>
                                                    </div>
                                                </div>
                                            );
                                        })}
                                    </div>
                                </>
                            )}
                        </section>
                    )}

                    {/* TAB 4: SEO Metadata Proposals Split Review (`frame:tkjr7j60pm`) */}
                    {activeTab === 'seo' && (
                        <section
                            id="inbox-panel-seo"
                            role="tabpanel"
                            aria-labelledby="inbox-tab-seo"
                            data-testid="inbox-seo-panel"
                        >
                            {seoProposals.length === 0 ? (
                                <div
                                    className="flex flex-col items-center justify-center rounded-xl border border-border bg-surface px-8 py-16 text-center"
                                    data-testid="seo-proposals-empty"
                                >
                                    <span className="grid h-11 w-11 place-items-center rounded-full bg-ai-soft text-ai">
                                        <AiIcon className="h-5 w-5" strokeWidth={1.75} />
                                    </span>
                                    <h2 className="mt-4 text-[16px] font-semibold text-ink">
                                        No pending SEO proposals
                                    </h2>
                                    <p className="mt-1.5 max-w-md text-[13px] text-ink-secondary">
                                        Staged meta title and description updates from Built-in AI
                                        appear here for review before updating entry frontmatter.
                                    </p>
                                </div>
                            ) : (
                                <div className="grid items-start gap-5 lg:grid-cols-[360px_minmax(0,1fr)]">
                                    {/* Left Selectable List (`frame:tkjr7j60pm` — 3px coral selected bar) */}
                                    <div className="overflow-hidden rounded-xl border border-border bg-surface">
                                        <div className="border-b border-border px-4 py-3 text-[12px] font-semibold text-ink">
                                            SEO proposals ({seoProposals.length})
                                        </div>
                                        <ul className="divide-y divide-border-row">
                                            {seoProposals.map((item) => {
                                                const active =
                                                    selectedSeoProposal?.id === item.id;
                                                return (
                                                    <li key={item.id}>
                                                        <button
                                                            type="button"
                                                            data-testid={`seo-proposal-item-${item.id}`}
                                                            onClick={() =>
                                                                setSelectedSeoId(item.id)
                                                            }
                                                            className={cn(
                                                                'relative block w-full px-4 py-3 text-left transition-colors cursor-pointer',
                                                                active
                                                                    ? 'bg-row-selected'
                                                                    : 'hover:bg-interactive-hover',
                                                            )}
                                                        >
                                                            {active && (
                                                                <span
                                                                    className="pointer-events-none absolute inset-y-0 left-0 w-[3px] bg-signal"
                                                                    aria-hidden="true"
                                                                />
                                                            )}
                                                            <div className="flex items-start justify-between gap-2">
                                                                <span className="truncate text-[13px] font-semibold text-ink">
                                                                    {item.entryTitle}
                                                                </span>
                                                                <StatusChip
                                                                    status={item.entryStatus}
                                                                />
                                                            </div>
                                                            <div className="mt-0.5 truncate font-mono text-[11.5px] text-ink-muted">
                                                                {item.entryUri}
                                                            </div>
                                                            <div className="mt-1 text-[11.5px] text-ink-secondary">
                                                                {item.missingSummary}
                                                            </div>
                                                        </button>
                                                    </li>
                                                );
                                            })}
                                        </ul>
                                    </div>

                                    {/* Right SEO Proposal Review Card (`frame:tkjr7j60pm`) */}
                                    {selectedSeoProposal && (
                                        <div
                                            data-testid="seo-proposal-detail"
                                            className="overflow-hidden rounded-xl border border-border bg-surface"
                                        >
                                            <div className="space-y-5 p-5">
                                                <div className="flex flex-wrap items-start justify-between gap-3">
                                                    <div className="space-y-1">
                                                        <h2 className="text-[18px] font-semibold text-ink">
                                                            {selectedSeoProposal.entryTitle}
                                                        </h2>
                                                        <div className="flex flex-wrap items-center gap-2 text-[12px] text-ink-muted">
                                                            <span>
                                                                {selectedSeoProposal.collectionTitle}
                                                            </span>
                                                            <span>·</span>
                                                            <code className="font-mono text-ink-secondary">
                                                                {selectedSeoProposal.entryUri}
                                                            </code>
                                                        </div>
                                                    </div>

                                                    {selectedSeoProposal.entryStatus ===
                                                    'published' ? (
                                                        <span className="inline-flex items-center gap-1.5 rounded-full border border-published/30 bg-published-soft px-2.5 py-0.5 text-[11.5px] font-medium text-published">
                                                            <CheckCircle2
                                                                className="h-3.5 w-3.5"
                                                                strokeWidth={1.75}
                                                                aria-hidden="true"
                                                            />
                                                            <span>
                                                                Published · stays live while in
                                                                review
                                                            </span>
                                                        </span>
                                                    ) : (
                                                        <StatusChip
                                                            status={selectedSeoProposal.entryStatus}
                                                        />
                                                    )}
                                                </div>

                                                {/* Violet-bordered info callout */}
                                                <div className="flex items-start gap-2.5 rounded-lg border border-ai-border bg-ai-soft px-4 py-3 text-[12.5px] text-ink-secondary">
                                                    <AiIcon
                                                        className="mt-0.5 h-4 w-4 shrink-0 text-ai"
                                                        strokeWidth={1.75}
                                                        aria-hidden="true"
                                                    />
                                                    <p>
                                                        Only{' '}
                                                        <code className="font-mono text-ink">
                                                            seo_title
                                                        </code>{' '}
                                                        and{' '}
                                                        <code className="font-mono text-ink">
                                                            seo_description
                                                        </code>{' '}
                                                        will be written on approval. Body copy is
                                                        untouched.
                                                    </p>
                                                </div>

                                                {/* Editable Meta Title */}
                                                <div className="space-y-1.5">
                                                    <div className="flex items-center justify-between">
                                                        <Label
                                                            htmlFor="seo-proposal-title"
                                                            className="text-[13px] font-medium"
                                                        >
                                                            Meta title
                                                        </Label>
                                                        <span className="font-mono text-[11.5px] text-ink-muted tabular-nums">
                                                            {seoTitleDraft.length} / 60
                                                        </span>
                                                    </div>
                                                    <Input
                                                        id="seo-proposal-title"
                                                        data-testid="seo-proposal-title-input"
                                                        value={seoTitleDraft}
                                                        disabled={
                                                            !selectedSeoProposal.canDecide ||
                                                            anyAltActionBusy
                                                        }
                                                        onChange={(e) =>
                                                            setSeoTitleDraft(e.target.value)
                                                        }
                                                    />
                                                    <p className="text-[11.5px] text-ink-muted">
                                                        Before:{' '}
                                                        <span className="italic">
                                                            {selectedSeoProposal.beforeTitle ||
                                                                'empty'}
                                                        </span>
                                                    </p>
                                                </div>

                                                {/* Editable Meta Description */}
                                                <div className="space-y-1.5">
                                                    <div className="flex items-center justify-between">
                                                        <Label
                                                            htmlFor="seo-proposal-desc"
                                                            className="text-[13px] font-medium"
                                                        >
                                                            Meta description
                                                        </Label>
                                                        <span className="font-mono text-[11.5px] text-ink-muted tabular-nums">
                                                            {seoDescDraft.length} / 160
                                                        </span>
                                                    </div>
                                                    <Textarea
                                                        id="seo-proposal-desc"
                                                        data-testid="seo-proposal-desc-input"
                                                        rows={3}
                                                        value={seoDescDraft}
                                                        disabled={
                                                            !selectedSeoProposal.canDecide ||
                                                            anyAltActionBusy
                                                        }
                                                        onChange={(e) =>
                                                            setSeoDescDraft(e.target.value)
                                                        }
                                                    />
                                                    <p className="text-[11.5px] text-ink-muted">
                                                        Before:{' '}
                                                        <span className="italic">
                                                            {selectedSeoProposal.beforeDescription ||
                                                                'empty'}
                                                        </span>
                                                    </p>
                                                </div>

                                                {/* Search Result Preview (`frame:tkjr7j60pm` — ink title) */}
                                                <div className="rounded-lg border border-border bg-subtle/40 p-4 space-y-1">
                                                    <div className="text-[10.5px] font-semibold uppercase tracking-[0.06em] text-ink-muted">
                                                        Search result preview
                                                    </div>
                                                    <div className="font-mono text-[12px] text-ink-muted">
                                                        {selectedSeoProposal.siteDomain}
                                                        {selectedSeoProposal.entryUri}
                                                    </div>
                                                    <div className="text-[16px] font-semibold text-ink leading-snug">
                                                        {seoTitleDraft ||
                                                            selectedSeoProposal.entryTitle}
                                                    </div>
                                                    <p className="text-[13px] leading-relaxed text-ink-secondary">
                                                        {seoDescDraft ||
                                                            'Add a meta description to preview how this entry appears in search results.'}
                                                    </p>
                                                </div>
                                            </div>

                                            {/* Footer Actions */}
                                            <div className="flex flex-wrap items-center justify-between gap-3 border-t border-border bg-surface px-5 py-3.5">
                                                <div className="flex flex-wrap items-center gap-2.5">
                                                    <Button
                                                        type="button"
                                                        size="sm"
                                                        disabled={
                                                            !selectedSeoProposal.canDecide ||
                                                            anyAltActionBusy ||
                                                            (!seoTitleDraft.trim() &&
                                                                !seoDescDraft.trim())
                                                        }
                                                        data-testid="btn-apply-seo-proposal"
                                                        onClick={() =>
                                                            void handleApproveSeoProposal(
                                                                selectedSeoProposal,
                                                            )
                                                        }
                                                        className="h-9 gap-1.5 px-3.5 text-[13px]"
                                                    >
                                                        {busyProposalId ===
                                                        selectedSeoProposal.id ? (
                                                            <Loader2 className="h-3.5 w-3.5 animate-spin" />
                                                        ) : (
                                                            <Check
                                                                className="h-4 w-4"
                                                                strokeWidth={2}
                                                            />
                                                        )}
                                                        <span>Apply SEO update</span>
                                                    </Button>

                                                    <Button
                                                        asChild
                                                        variant="outline"
                                                        size="sm"
                                                        className="h-9 gap-1.5 px-3 text-[13px]"
                                                    >
                                                        <Link href={selectedSeoProposal.editUrl}>
                                                            <SquarePen
                                                                className="h-3.5 w-3.5"
                                                                strokeWidth={1.75}
                                                            />
                                                            <span>Open in editor</span>
                                                        </Link>
                                                    </Button>
                                                </div>

                                                <Button
                                                    type="button"
                                                    variant="ghost"
                                                    size="sm"
                                                    disabled={
                                                        !selectedSeoProposal.canDecide ||
                                                        anyAltActionBusy
                                                    }
                                                    data-testid="btn-reject-seo-proposal"
                                                    onClick={() =>
                                                        void handleRejectProposal(
                                                            selectedSeoProposal.id,
                                                            selectedSeoProposal.rejectUrl,
                                                            `SEO update for ${selectedSeoProposal.entryTitle}`,
                                                        )
                                                    }
                                                    className="h-9 gap-1.5 px-3 text-[13px] text-danger hover:bg-danger-soft hover:text-danger"
                                                >
                                                    <X className="h-3.5 w-3.5" strokeWidth={2} />
                                                    <span>Reject</span>
                                                </Button>
                                            </div>
                                        </div>
                                    )}
                                </div>
                            )}
                        </section>
                    )}
                </div>
            </StudioLayout>

            {/* 480px Confirm Dialog: Reject & Discard / Revert (snapshotted target prevents TOCTOU) */}
            <AlertDialog
                open={rejectTarget !== null}
                onOpenChange={(open) => {
                    if (!rejecting && !open) {
                        setRejectTarget(null);
                        setRejectBacklinks(null);
                    }
                }}
            >
                <AlertDialogContent>
                    <AlertDialogHeader>
                        <AlertDialogTitle>
                            {rejectTarget?.isNewEntry
                                ? `Reject & discard "${rejectTarget?.entryTitle}"?`
                                : `Reject & revert "${rejectTarget?.entryTitle}"?`}
                        </AlertDialogTitle>
                        <AlertDialogDescription>
                            {rejectTarget?.isNewEntry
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
                                    : rejectTarget?.isNewEntry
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
