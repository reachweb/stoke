/**
 * Reusable inline `Approval required` card (`frame:xe05r5do3d`) shared by both
 * `AiStudioDrawer` and `AiInbox` durable `AiEditorialTaskWorkflow` pauses.
 *
 * Extracted into its own module so `AiInbox` does not pull the SSE chat studio
 * bundle into its dependency graph, and supports both single-call immediate
 * submission and multi-call batch decision staging (`byId` map).
 */

import * as React from 'react';
import { Check, X } from 'lucide-react';
import {
    FieldDiffViewer,
    type FieldDiffDescriptor,
} from '@/components/studio/FieldDiffViewer';
import { Button } from '@/components/ui/button';
import { Textarea } from '@/components/ui/textarea';
import { cn } from '@/lib/utils';
import type { AiPendingApprovalDto } from '@/types/ai';

export interface AiApprovalDecisionPayload {
    action: 'approve' | 'edit' | 'reject';
    arguments?: Record<string, unknown>;
    reason?: string;
}

export interface AiApprovalCardProps {
    approval: AiPendingApprovalDto;
    /** Optional current entry field values for rendering before/after diffs on `upsert_entry_draft`. */
    currentEntryData?: Record<string, unknown>;
    /** Optional current entry body markdown for before/after diffs on `body_markdown`. */
    currentBodyMarkdown?: string | null;
    busy?: boolean;
    /** Allows admins on another user's durable task to only Reject while owners can Approve/Edit. */
    canApprove?: boolean;
    /**
     * When `true` (multiple pending approvals in one turn), clicking Approve/Edit/Reject stages
     * the decision for this card instead of firing a single-ID POST that would 409 on the server.
     */
    batchMode?: boolean;
    /** Currently staged decision for this card when `batchMode === true`. */
    stagedDecision?: AiApprovalDecisionPayload | null;
    onDecide: (
        callId: string,
        decision: AiApprovalDecisionPayload,
    ) => void | Promise<void>;
    className?: string;
}

function readOwnField(
    obj: Record<string, unknown> | undefined,
    key: string,
): unknown {
    if (!obj || !Object.prototype.hasOwnProperty.call(obj, key)) {
        return null;
    }
    return obj[key] ?? null;
}

export function buildProposedFieldDiffs(
    approval: AiPendingApprovalDto,
    currentEntryData?: Record<string, unknown>,
    currentBodyMarkdown?: string | null,
): FieldDiffDescriptor[] {
    const args = approval.arguments ?? {};
    const descriptors: FieldDiffDescriptor[] = [];

    if (approval.tool === 'upsert_entry_draft') {
        for (const metaKey of ['collection', 'site', 'id', 'published_at', 'origin_id']) {
            if (Object.prototype.hasOwnProperty.call(args, metaKey) && args[metaKey] !== undefined) {
                descriptors.push({
                    handle: metaKey,
                    label: metaKey,
                    leftValue: readOwnField(currentEntryData, metaKey),
                    rightValue: args[metaKey],
                });
            }
        }
        const patchData =
            args.data && typeof args.data === 'object' && !Array.isArray(args.data)
                ? (args.data as Record<string, unknown>)
                : {};
        const mergedPatch: Record<string, unknown> = { ...patchData };
        for (const topKey of ['title', 'summary', 'slug', 'status', 'tags']) {
            if (
                Object.prototype.hasOwnProperty.call(args, topKey) &&
                !Object.prototype.hasOwnProperty.call(mergedPatch, topKey)
            ) {
                mergedPatch[topKey] = args[topKey];
            }
        }
        for (const [key, nextVal] of Object.entries(mergedPatch)) {
            descriptors.push({
                handle: key,
                label: key,
                leftValue: readOwnField(currentEntryData, key),
                rightValue: nextVal,
            });
        }
        if (typeof args.body_markdown === 'string') {
            descriptors.push({
                handle: 'body_markdown',
                label: 'body_markdown',
                type: 'markdown',
                leftValue: currentBodyMarkdown ?? null,
                rightValue: args.body_markdown,
            });
        }
        return descriptors;
    }

    if (approval.tool === 'update_asset_meta') {
        for (const key of ['path', 'alt', 'caption', 'credit']) {
            if (Object.prototype.hasOwnProperty.call(args, key)) {
                descriptors.push({
                    handle: key,
                    label: key,
                    leftValue: null,
                    rightValue: args[key],
                });
            }
        }
        return descriptors;
    }

    for (const [key, val] of Object.entries(args)) {
        descriptors.push({
            handle: key,
            label: key,
            leftValue: null,
            rightValue: val,
        });
    }
    return descriptors;
}

export function AiApprovalCard({
    approval,
    currentEntryData,
    currentBodyMarkdown,
    busy = false,
    canApprove = true,
    batchMode = false,
    stagedDecision = null,
    onDecide,
    className,
}: AiApprovalCardProps) {
    const serializedArgs = React.useMemo(
        () => JSON.stringify(approval.arguments ?? {}, null, 2),
        [approval.arguments],
    );
    const [editingArgs, setEditingArgs] = React.useState(false);
    const [argsDraft, setArgsDraft] = React.useState(serializedArgs);
    const [argsError, setArgsError] = React.useState<string | null>(null);
    const prevApprovalIdRef = React.useRef(approval.id);

    // Only reset draft JSON when `approval.id` changes or when incoming args changed while not
    // actively editing — preventing 4s Inertia/Reverb polls from wiping in-progress edits.
    React.useEffect(() => {
        const idChanged = prevApprovalIdRef.current !== approval.id;
        prevApprovalIdRef.current = approval.id;
        if (idChanged) {
            setArgsDraft(serializedArgs);
            setEditingArgs(false);
            setArgsError(null);
            return;
        }
        if (!editingArgs) {
            setArgsDraft(serializedArgs);
        }
    }, [approval.id, serializedArgs, editingArgs]);

    const diffFields = React.useMemo(
        () => buildProposedFieldDiffs(approval, currentEntryData, currentBodyMarkdown),
        [approval, currentEntryData, currentBodyMarkdown],
    );

    const handleSubmitEdit = async () => {
        setArgsError(null);
        let parsed: unknown;
        try {
            parsed = JSON.parse(argsDraft);
        } catch (err) {
            setArgsError(err instanceof Error ? err.message : 'Invalid JSON syntax.');
            return;
        }
        if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
            setArgsError('Arguments must be a JSON object.');
            return;
        }
        await onDecide(approval.id, {
            action: 'edit',
            arguments: parsed as Record<string, unknown>,
        });
        if (batchMode) {
            setEditingArgs(false);
        }
    };

    const approveLabel = batchMode
        ? stagedDecision?.action === 'approve'
            ? 'Queued: Approve'
            : 'Queue approve'
        : busy
          ? 'Applying…'
          : 'Approve & apply';
    const editSubmitLabel = batchMode
        ? 'Queue edited args'
        : busy
          ? 'Applying…'
          : 'Apply edited args';
    const rejectLabel = batchMode
        ? stagedDecision?.action === 'reject'
            ? 'Queued: Reject'
            : 'Queue reject'
        : 'Reject';

    return (
        <div
            data-testid={`ai-approval-card-${approval.id}`}
            className={cn(
                'overflow-hidden rounded-lg border border-border border-l-[3px] border-l-ai bg-surface shadow-sm',
                className,
            )}
        >
            {/* Card Header (`frame:xe05r5do3d`) */}
            <div className="space-y-0.5 border-b border-border px-3.5 py-2.5">
                <div className="flex items-center justify-between gap-2">
                    <div className="flex items-center gap-2 min-w-0">
                        <span className="text-[13px] font-semibold text-ink">
                            Approval required
                        </span>
                        {batchMode && stagedDecision && (
                            <span
                                data-testid={`ai-approval-staged-${approval.id}`}
                                className={cn(
                                    'inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-[11px] font-medium',
                                    stagedDecision.action === 'reject'
                                        ? 'bg-danger-soft text-danger'
                                        : 'bg-ai-soft text-ai',
                                )}
                            >
                                {stagedDecision.action === 'reject' ? (
                                    <X className="h-3 w-3" strokeWidth={2} />
                                ) : (
                                    <Check className="h-3 w-3" strokeWidth={2} />
                                )}
                                {stagedDecision.action === 'approve'
                                    ? 'Will approve'
                                    : stagedDecision.action === 'edit'
                                      ? 'Will apply edited args'
                                      : 'Will reject'}
                            </span>
                        )}
                    </div>
                    <code className="truncate font-mono text-[12px] font-medium text-ai">
                        {approval.tool}
                    </code>
                </div>
                {approval.reason && (
                    <p className="text-[12px] leading-snug text-ink-muted">
                        {approval.reason}
                    </p>
                )}
            </div>

            {/* Body: Unified FieldDiffViewer or JSON Argument Editor */}
            <div className="p-3.5">
                {editingArgs ? (
                    <div className="space-y-2">
                        <label
                            htmlFor={`edit-args-${approval.id}`}
                            className="block text-[11.5px] font-medium text-ink-secondary"
                        >
                            Edit JSON arguments for{' '}
                            <code className="font-mono text-ink">{approval.tool}</code>
                        </label>
                        <Textarea
                            id={`edit-args-${approval.id}`}
                            data-testid={`ai-approval-edit-textarea-${approval.id}`}
                            rows={7}
                            value={argsDraft}
                            onChange={(e) => {
                                setArgsDraft(e.target.value);
                                setArgsError(null);
                            }}
                            className="font-mono text-[12px] leading-relaxed"
                        />
                        {argsError && (
                            <p role="alert" className="text-xs text-danger">
                                {argsError}
                            </p>
                        )}
                    </div>
                ) : diffFields.length > 0 ? (
                    <FieldDiffViewer
                        fields={diffFields}
                        leftLabel="Current"
                        rightLabel="Proposed"
                        viewMode="unified"
                        hideSummaryBar
                        hideLineNumbers
                        showUnchangedFields
                        className="space-y-2"
                    />
                ) : (
                    <pre className="overflow-x-auto rounded-md border border-border bg-subtle/50 p-2.5 font-mono text-[11.5px] text-ink-secondary">
                        {serializedArgs}
                    </pre>
                )}
            </div>

            {/* Footer Action Buttons (`frame:xe05r5do3d`) */}
            <div className="flex flex-wrap items-center justify-between gap-2 border-t border-border bg-surface px-3.5 py-2.5">
                <div className="flex flex-wrap items-center gap-2">
                    {canApprove && !editingArgs && (
                        <>
                            <Button
                                type="button"
                                size="sm"
                                disabled={busy}
                                data-testid={`ai-approval-approve-${approval.id}`}
                                onClick={() => void onDecide(approval.id, { action: 'approve' })}
                                className="h-8 px-3 text-[12.5px]"
                            >
                                {approveLabel}
                            </Button>
                            <Button
                                type="button"
                                variant="outline"
                                size="sm"
                                disabled={busy}
                                data-testid={`ai-approval-edit-${approval.id}`}
                                onClick={() => setEditingArgs(true)}
                                className="h-8 px-3 text-[12.5px]"
                            >
                                Edit args
                            </Button>
                        </>
                    )}

                    {canApprove && editingArgs && (
                        <>
                            <Button
                                type="button"
                                size="sm"
                                disabled={busy}
                                data-testid={`ai-approval-save-edit-${approval.id}`}
                                onClick={() => void handleSubmitEdit()}
                                className="h-8 px-3 text-[12.5px]"
                            >
                                {editSubmitLabel}
                            </Button>
                            <Button
                                type="button"
                                variant="outline"
                                size="sm"
                                disabled={busy}
                                onClick={() => {
                                    setArgsDraft(serializedArgs);
                                    setEditingArgs(false);
                                    setArgsError(null);
                                }}
                                className="h-8 px-3 text-[12.5px]"
                            >
                                Cancel
                            </Button>
                        </>
                    )}
                </div>

                <Button
                    type="button"
                    variant="outline"
                    size="sm"
                    disabled={busy}
                    data-testid={`ai-approval-reject-${approval.id}`}
                    onClick={() => void onDecide(approval.id, { action: 'reject' })}
                    className="h-8 border-danger-border px-3 text-[12.5px] text-danger hover:bg-danger-soft hover:text-danger"
                >
                    {rejectLabel}
                </Button>
            </div>
        </div>
    );
}
