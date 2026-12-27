/**
 * AI Studio 480px Right-Edge Slideout Drawer (`R8.1` Wave 6, `frame:xe05r5do3d`).
 *
 * Reuses Stoke's `SlideoutDrawer.tsx` shell, `AiApprovalCard.tsx`, and `useAiStudioSession.ts`:
 * - Conversation switcher dropdown + `+ New` conversation button + safe delete confirmation
 *   outside ARIA `role="menu"`.
 * - Native SSE streaming (`POST /cp/api/ai/chat`) with live AI Violet activity indicator.
 * - Mono `ToolContext::progress` pills (`running`, `done`, `error`, `denied`).
 * - Single-call instant approval and multi-call batch decision staging (`byId`) preventing
 *   `409 approval_mismatch` deadlocks.
 * - Suspends parent `⌘S` save shortcuts while mounted (`useSuspendSaveShortcut(true)`).
 */

import * as React from 'react';
import {
    AlertCircle,
    Check,
    ChevronDown,
    Loader2,
    Lock,
    Plus,
    Square,
    Trash2,
    X,
} from 'lucide-react';
import { AiIcon } from '@/components/icons/AiIcon';
import {
    AiApprovalCard,
    type AiApprovalCardProps,
    type AiApprovalDecisionPayload,
} from '@/components/studio/AiApprovalCard';
import { Button } from '@/components/ui/button';
import {
    DropdownMenu,
    DropdownMenuContent,
    DropdownMenuItem,
    DropdownMenuSeparator,
    DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import { Kbd } from '@/components/ui/kbd';
import {
    useAiStudioSession,
    type AiEntryMutationEvent,
    type AiStudioEntryContext,
} from '@/hooks/useAiStudioSession';
import { useSuspendSaveShortcut } from '@/hooks/useHotkeys';
import { stripEntryContextTag } from '@/lib/aiStream';
import { cn } from '@/lib/utils';
import type { AiPendingApprovalDto } from '@/types/ai';

export { AiApprovalCard };
export type { AiApprovalCardProps, AiApprovalDecisionPayload, AiEntryMutationEvent, AiStudioEntryContext };

export interface AiStudioDrawerBodyProps {
    cpPrefix: string;
    site: string;
    modelTier: string;
    draftOnlyPolicy: boolean;
    entryContext?: AiStudioEntryContext;
    onEntryMutated?: (mutations: AiEntryMutationEvent[]) => void;
    onClose: () => void;
}

function formatTierLabel(tier: string): string {
    if (!tier) return 'Balanced';
    return `${tier.charAt(0).toUpperCase()}${tier.slice(1).toLowerCase()}`;
}

/**
 * Returns `true` only when a proposed `upsert_entry_draft` targets the currently open entry,
 * ensuring `FieldDiffViewer` never shows misleading red deletions from an unrelated entry.
 */
function approvalTargetsOpenEntry(
    approval: AiPendingApprovalDto,
    entryContext?: AiStudioEntryContext,
    conversationSite?: string | null,
): boolean {
    if (!entryContext || approval.tool !== 'upsert_entry_draft') return false;
    const args = approval.arguments ?? {};
    const argId =
        typeof args.id === 'string' && args.id.trim()
            ? args.id.trim()
            : typeof args.entry_id === 'string' && args.entry_id.trim()
              ? args.entry_id.trim()
              : null;
    if (argId) {
        return Boolean(entryContext.entryId && argId === entryContext.entryId);
    }
    const argCol = typeof args.collection === 'string' ? args.collection.trim() : null;
    const argSlug = typeof args.slug === 'string' ? args.slug.trim() : null;
    const argSite =
        typeof args.site === 'string' && args.site.trim()
            ? args.site.trim()
            : (conversationSite ?? '');
    return Boolean(
        argCol &&
            argSlug &&
            argCol === entryContext.collection &&
            argSlug === entryContext.slug &&
            argSite === entryContext.site,
    );
}

/**
 * Full 480px AI Studio body mounted inside `SlideoutDrawer.tsx` (`frame:xe05r5do3d`).
 */
export function AiStudioDrawerBody({
    cpPrefix,
    site,
    modelTier,
    draftOnlyPolicy,
    entryContext,
    onEntryMutated,
    onClose,
}: AiStudioDrawerBodyProps) {
    // Suspend parent Entry Editor `Cmd+S` while AI Studio modal drawer is open.
    useSuspendSaveShortcut(true);

    const {
        conversations,
        loadingConversations,
        activeConversationId,
        activeConversationSite,
        activeConversationTitle,
        turns,
        pendingApprovals,
        stagedDecisions,
        streaming,
        decidingApproval,
        errorMessage,
        inputText,
        setInputText,
        loadConversation,
        handleNewConversation,
        handleDeleteConversation,
        handleSendMessage,
        handleCardDecision,
        handleApproveAllPending,
        handleRejectAllPending,
        handleSubmitStagedBatch,
        stopStreaming,
    } = useAiStudioSession({
        cpPrefix,
        site,
        entryContext,
        onEntryMutated,
    });

    const [confirmDeleteActive, setConfirmDeleteActive] = React.useState(false);
    const [deletingActive, setDeletingActive] = React.useState(false);
    const scrollContainerRef = React.useRef<HTMLDivElement | null>(null);
    const scrollBottomRef = React.useRef<HTMLDivElement | null>(null);
    const composerRef = React.useRef<HTMLTextAreaElement | null>(null);

    React.useEffect(() => {
        setConfirmDeleteActive(false);
    }, [activeConversationId]);

    // Focus composer on mount when no pending approval cards require review.
    React.useEffect(() => {
        if (pendingApprovals.length === 0) {
            requestAnimationFrame(() => {
                composerRef.current?.focus();
            });
        }
        // Intentionally run once on drawer mount.
        // eslint-disable-next-line react-hooks/exhaustive-deps
    }, []);

    // Only auto-scroll if the reader is already near the bottom of the thread (no jitter).
    React.useEffect(() => {
        const container = scrollContainerRef.current;
        if (!container) return;
        const distanceFromBottom =
            container.scrollHeight - container.scrollTop - container.clientHeight;
        if (distanceFromBottom < 120) {
            scrollBottomRef.current?.scrollIntoView({ behavior: 'auto', block: 'end' });
        }
    }, [turns, pendingApprovals, streaming]);

    const isMultiApproval = pendingApprovals.length > 1;
    const stagedCount = pendingApprovals.filter((a) => Boolean(stagedDecisions[a.id])).length;
    const allStaged = isMultiApproval && stagedCount === pendingApprovals.length;
    const approvalBusy = decidingApproval || streaming;

    const starterPrompts = entryContext
        ? [
              'Check the links in this entry, then tighten the title, summary, and tags for search.',
              'Suggest clearer section headings and highlight any missing context.',
              'Review this entry against its Blueprint requirements.',
          ]
        : [
              'Validate the project and summarize any broken links.',
              'Search recent articles about flat-file workflows.',
          ];

    return (
        <div
            data-testid="ai-studio-drawer"
            className="flex h-full min-h-0 flex-1 flex-col bg-surface text-ink"
        >
            {/* Header (`frame:xe05r5do3d`) */}
            <header className="flex h-[52px] shrink-0 items-center justify-between gap-2 border-b border-border px-4">
                <div className="flex min-w-0 items-center gap-2">
                    <AiIcon
                        className="h-4 w-4 shrink-0 text-ai"
                        strokeWidth={1.75}
                        aria-hidden="true"
                    />
                    <span className="shrink-0 text-[14px] font-semibold text-ink">
                        AI Studio
                    </span>

                    <DropdownMenu>
                        <DropdownMenuTrigger asChild>
                            <button
                                type="button"
                                aria-label={`Switch conversation: ${activeConversationTitle}`}
                                data-testid="ai-studio-conversation-switcher"
                                className="inline-flex h-7 max-w-[175px] items-center gap-1.5 rounded-md border border-border bg-surface px-2 text-[12px] font-medium text-ink transition-colors hover:bg-subtle cursor-pointer"
                            >
                                <span className="truncate">{activeConversationTitle}</span>
                                <ChevronDown
                                    className="h-3.5 w-3.5 shrink-0 text-ink-muted"
                                    aria-hidden="true"
                                />
                            </button>
                        </DropdownMenuTrigger>
                        <DropdownMenuContent align="start" className="w-[260px]">
                            <DropdownMenuItem onSelect={handleNewConversation}>
                                <Plus className="mr-2 h-3.5 w-3.5" />
                                <span>New conversation</span>
                            </DropdownMenuItem>
                            <DropdownMenuSeparator />
                            {loadingConversations && conversations.length === 0 ? (
                                <div className="px-2.5 py-2 text-xs text-ink-muted">
                                    Loading conversations…
                                </div>
                            ) : conversations.length === 0 ? (
                                <div className="px-2.5 py-2 text-xs text-ink-muted">
                                    No saved conversations yet.
                                </div>
                            ) : (
                                conversations.map((conv) => (
                                    <DropdownMenuItem
                                        key={conv.id}
                                        onSelect={() => void loadConversation(conv.id)}
                                        className="flex items-center justify-between gap-2"
                                    >
                                        <span className="truncate">
                                            {stripEntryContextTag(conv.title) || conv.title}
                                        </span>
                                        {conv.awaitingApproval && (
                                            <span className="ml-auto shrink-0 rounded-sm bg-ai-soft px-1.5 py-0.5 text-[10px] font-medium text-ai">
                                                Approval
                                            </span>
                                        )}
                                    </DropdownMenuItem>
                                ))
                            )}
                        </DropdownMenuContent>
                    </DropdownMenu>

                    {activeConversationSite && activeConversationSite !== site && (
                        <span
                            title={`This conversation belongs to site "${activeConversationSite}"`}
                            className="shrink-0 rounded-sm border border-border bg-subtle px-1.5 py-0.5 font-mono text-[10px] uppercase text-ink-secondary"
                        >
                            {activeConversationSite}
                        </span>
                    )}
                </div>

                <div className="flex shrink-0 items-center gap-1">
                    {activeConversationId && !confirmDeleteActive && (
                        <button
                            type="button"
                            aria-label="Delete active conversation"
                            data-testid="ai-studio-delete-conv-btn"
                            onClick={() => setConfirmDeleteActive(true)}
                            className="inline-flex h-7 w-7 items-center justify-center rounded-sm text-ink-muted transition-colors hover:bg-danger-soft hover:text-danger cursor-pointer"
                        >
                            <Trash2 className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />
                        </button>
                    )}
                    <button
                        type="button"
                        data-testid="ai-studio-new-btn"
                        onClick={handleNewConversation}
                        className="inline-flex h-7 items-center gap-1 rounded-sm px-2 text-[12px] font-medium text-ink-secondary transition-colors hover:bg-subtle hover:text-ink cursor-pointer"
                    >
                        <Plus className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />
                        <span>New</span>
                    </button>
                    <button
                        type="button"
                        aria-label="Close AI Studio"
                        onClick={onClose}
                        className="inline-flex h-7 w-7 items-center justify-center rounded-sm text-ink-muted transition-colors hover:bg-subtle hover:text-ink cursor-pointer"
                    >
                        <X className="h-4 w-4" strokeWidth={1.75} aria-hidden="true" />
                    </button>
                </div>
            </header>

            {confirmDeleteActive && activeConversationId && (
                <div
                    role="alert"
                    className="flex items-center justify-between gap-2 border-b border-danger-border bg-danger-soft px-4 py-2 text-xs text-danger"
                >
                    <span className="truncate">
                        Delete “{activeConversationTitle}”?
                    </span>
                    <div className="flex shrink-0 items-center gap-1.5">
                        <Button
                            type="button"
                            size="sm"
                            variant="outline"
                            disabled={deletingActive}
                            onClick={() => setConfirmDeleteActive(false)}
                            className="h-6 px-2 text-[11px]"
                        >
                            Cancel
                        </Button>
                        <Button
                            type="button"
                            size="sm"
                            variant="destructive"
                            disabled={deletingActive}
                            data-testid="ai-studio-confirm-delete-conv-btn"
                            onClick={async () => {
                                setDeletingActive(true);
                                await handleDeleteConversation(
                                    activeConversationId,
                                    activeConversationTitle,
                                );
                                setDeletingActive(false);
                                setConfirmDeleteActive(false);
                            }}
                            className="h-6 px-2 text-[11px]"
                        >
                            {deletingActive ? 'Deleting…' : 'Delete'}
                        </Button>
                    </div>
                </div>
            )}

            {/* Scrollable Chat Thread (`frame:xe05r5do3d`) */}
            <div
                ref={scrollContainerRef}
                className="flex-1 space-y-4 overflow-y-auto px-4 py-4"
            >
                {turns.length === 0 && pendingApprovals.length === 0 ? (
                    <div className="space-y-4 py-6">
                        <div className="space-y-1.5">
                            <div className="inline-flex h-8 w-8 items-center justify-center rounded-md border border-ai-border bg-ai-soft text-ai">
                                <AiIcon className="h-4 w-4" strokeWidth={1.75} />
                            </div>
                            <h3 className="text-[14px] font-semibold text-ink">
                                Editorial Studio assistant
                            </h3>
                            <p className="text-[13px] leading-relaxed text-ink-secondary">
                                {entryContext
                                    ? `Ask about “${entryContext.title}” — inspect links, search related entries, or propose Blueprint-validated edits.`
                                    : 'Inspect collections, validate Blueprints, check broken links, or propose draft updates.'}
                            </p>
                        </div>

                        <div className="space-y-1.5">
                            {starterPrompts.map((prompt) => (
                                <button
                                    key={prompt}
                                    type="button"
                                    disabled={streaming}
                                    onClick={() => void handleSendMessage(prompt)}
                                    className="block w-full rounded-md border border-border bg-surface px-3 py-2 text-left text-[12.5px] text-ink-secondary transition-colors hover:border-border-strong hover:bg-subtle hover:text-ink disabled:cursor-not-allowed disabled:opacity-50 cursor-pointer"
                                >
                                    {prompt}
                                </button>
                            ))}
                        </div>
                    </div>
                ) : (
                    turns.map((turn) =>
                        turn.role === 'user' ? (
                            <div key={turn.id} className="flex justify-end">
                                <div className="max-w-[88%] rounded-lg bg-subtle px-3.5 py-2.5 text-[13.5px] leading-relaxed text-ink">
                                    {turn.text}
                                </div>
                            </div>
                        ) : (
                            <div key={turn.id} className="space-y-2.5">
                                {turn.tools.length > 0 && (
                                    <div className="flex flex-col items-start gap-1.5">
                                        {turn.tools.map((tool) => (
                                            <span
                                                key={tool.id}
                                                data-testid={`ai-tool-pill-${tool.name}`}
                                                className={cn(
                                                    'inline-flex max-w-full items-center gap-1.5 rounded-md border px-2.5 py-1 font-mono text-[11.5px]',
                                                    tool.status === 'running'
                                                        ? 'border-ai-border bg-ai-soft/70 text-ai'
                                                        : tool.status === 'error' ||
                                                            tool.status === 'denied'
                                                          ? 'border-danger-border bg-danger-soft text-danger'
                                                          : 'border-border bg-surface text-ink-secondary',
                                                )}
                                            >
                                                {tool.status === 'running' ? (
                                                    <Loader2
                                                        className="h-3 w-3 shrink-0 animate-spin"
                                                        aria-hidden="true"
                                                    />
                                                ) : tool.status === 'error' ||
                                                  tool.status === 'denied' ? (
                                                    <X
                                                        className="h-3 w-3 shrink-0"
                                                        strokeWidth={2}
                                                        aria-hidden="true"
                                                    />
                                                ) : (
                                                    <Check
                                                        className="h-3 w-3 shrink-0 text-published"
                                                        strokeWidth={2}
                                                        aria-hidden="true"
                                                    />
                                                )}
                                                <span className="truncate font-medium text-ink">
                                                    {tool.name}
                                                </span>
                                                <span
                                                    className="text-ink-disabled"
                                                    aria-hidden="true"
                                                >
                                                    ·
                                                </span>
                                                <span className="truncate">{tool.summary}</span>
                                            </span>
                                        ))}
                                    </div>
                                )}

                                {turn.text && (
                                    <div className="whitespace-pre-wrap text-[13.5px] leading-[1.6] text-ink">
                                        {turn.text}
                                    </div>
                                )}

                                {turn.streaming && (
                                    <div
                                        data-testid="ai-studio-streaming-indicator"
                                        className="inline-flex items-center gap-1.5 text-[12px] font-medium text-ai"
                                    >
                                        <span
                                            className="inline-flex items-center gap-0.5"
                                            aria-hidden="true"
                                        >
                                            <span className="h-1 w-1 animate-pulse rounded-full bg-ai" />
                                            <span className="h-1 w-1 animate-pulse rounded-full bg-ai [animation-delay:150ms]" />
                                            <span className="h-1 w-1 animate-pulse rounded-full bg-ai [animation-delay:300ms]" />
                                        </span>
                                        <span>Writing</span>
                                    </div>
                                )}
                            </div>
                        ),
                    )
                )}

                {/* Pending Inline Tool Approval Cards (`frame:xe05r5do3d`) */}
                {pendingApprovals.map((approval) => {
                    const targetsOpen = approvalTargetsOpenEntry(
                        approval,
                        entryContext,
                        activeConversationSite ?? site,
                    );
                    return (
                        <AiApprovalCard
                            key={approval.id}
                            approval={approval}
                            currentEntryData={targetsOpen ? entryContext?.currentData : undefined}
                            currentBodyMarkdown={
                                targetsOpen ? entryContext?.bodyMarkdown : undefined
                            }
                            busy={approvalBusy}
                            batchMode={isMultiApproval}
                            stagedDecision={stagedDecisions[approval.id] ?? null}
                            onDecide={handleCardDecision}
                        />
                    );
                })}

                {/* Multi-Tool-Call Batch Submission Bar (`P0 #3`) */}
                {isMultiApproval && (
                    <div
                        data-testid="ai-approval-batch-bar"
                        className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-ai-border bg-ai-soft/40 px-3 py-2.5"
                    >
                        <span className="text-[12px] font-medium text-ink">
                            {pendingApprovals.length} pending calls · {stagedCount}/
                            {pendingApprovals.length} decided
                        </span>
                        <div className="flex flex-wrap items-center gap-1.5">
                            <Button
                                type="button"
                                size="sm"
                                disabled={approvalBusy}
                                data-testid="ai-approval-batch-submit"
                                onClick={() =>
                                    void (allStaged
                                        ? handleSubmitStagedBatch()
                                        : handleApproveAllPending())
                                }
                                className="h-7 px-2.5 text-[12px]"
                            >
                                {approvalBusy
                                    ? 'Submitting…'
                                    : allStaged
                                      ? `Submit all (${pendingApprovals.length})`
                                      : `Approve all (${pendingApprovals.length})`}
                            </Button>
                            <Button
                                type="button"
                                variant="outline"
                                size="sm"
                                disabled={approvalBusy}
                                data-testid="ai-approval-batch-reject-all"
                                onClick={() => void handleRejectAllPending()}
                                className="h-7 border-danger-border px-2.5 text-[12px] text-danger hover:bg-danger-soft hover:text-danger"
                            >
                                Reject all
                            </Button>
                        </div>
                    </div>
                )}

                {errorMessage && (
                    <div
                        role="alert"
                        className="flex items-start gap-2 rounded-md border border-danger-border bg-danger-soft px-3 py-2 text-xs text-danger"
                    >
                        <AlertCircle
                            className="mt-0.5 h-3.5 w-3.5 shrink-0"
                            aria-hidden="true"
                        />
                        <span>{errorMessage}</span>
                    </div>
                )}

                <div ref={scrollBottomRef} />
            </div>

            {/* Composer Footer (`frame:xe05r5do3d`) */}
            <footer className="shrink-0 space-y-2 border-t border-border bg-surface px-4 pb-3 pt-3">
                <div className="rounded-lg border border-border bg-surface transition-colors focus-within:border-border-focus">
                    <textarea
                        ref={composerRef}
                        rows={2}
                        data-testid="ai-studio-composer-input"
                        disabled={streaming || pendingApprovals.length > 0}
                        value={inputText}
                        onChange={(e) => setInputText(e.target.value)}
                        onKeyDown={(e) => {
                            if (
                                e.key === 'Enter' &&
                                !e.shiftKey &&
                                !e.nativeEvent.isComposing &&
                                e.keyCode !== 229
                            ) {
                                e.preventDefault();
                                void handleSendMessage();
                            }
                        }}
                        placeholder={
                            pendingApprovals.length > 0
                                ? 'Resolve pending approval above before continuing…'
                                : entryContext
                                  ? 'Ask about this entry…'
                                  : 'Ask AI Studio…'
                        }
                        aria-label="Ask AI Studio"
                        className="block w-full resize-none bg-transparent px-3 pt-2.5 text-[13px] leading-relaxed text-ink placeholder:text-ink-muted focus:outline-none disabled:cursor-not-allowed disabled:opacity-60"
                    />
                    <div className="flex items-center justify-between gap-2 px-2.5 pb-2 pt-1">
                        <span className="inline-flex h-6 items-center gap-1 rounded-sm bg-subtle px-2 text-[11.5px] font-medium text-ink-secondary">
                            <span>{formatTierLabel(modelTier)}</span>
                        </span>

                        {streaming ? (
                            <Button
                                type="button"
                                variant="outline"
                                size="sm"
                                onClick={stopStreaming}
                                className="h-7 gap-1.5 px-2.5 text-[12px]"
                            >
                                <Square
                                    className="h-3 w-3 fill-current"
                                    aria-hidden="true"
                                />
                                <span>Stop</span>
                            </Button>
                        ) : (
                            <button
                                type="button"
                                disabled={!inputText.trim() || pendingApprovals.length > 0}
                                data-testid="ai-studio-send-btn"
                                onClick={() => void handleSendMessage()}
                                className="inline-flex h-7 items-center gap-1.5 rounded-sm px-2 text-[12px] font-medium text-ink-secondary transition-colors hover:bg-subtle hover:text-ink disabled:cursor-not-allowed disabled:opacity-45 cursor-pointer"
                            >
                                <Kbd>↵</Kbd>
                                <span>Send</span>
                            </button>
                        )}
                    </div>
                </div>

                <div className="flex items-center gap-1.5 text-[11.5px] text-ink-muted">
                    <Lock className="h-3 w-3 shrink-0" strokeWidth={1.75} aria-hidden="true" />
                    <span>
                        {draftOnlyPolicy
                            ? 'Draft-only mode'
                            : 'Sensitive writes require approval'}
                    </span>
                </div>
            </footer>
        </div>
    );
}
