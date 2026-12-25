/**
 * Stateful session hook owning `AiStudioDrawer`'s SSE streaming lifecycle,
 * conversation history, monotonic epoch cancellation, cross-site approval routing,
 * and multi-tool-call batch decision staging (`P0 #3`, `P1 #13`, `P1 #14`).
 */

import * as React from 'react';
import { toast } from 'sonner';
import type { AiApprovalDecisionPayload } from '@/components/studio/AiApprovalCard';
import {
    consumeAiSseResponse,
    hydrateConversationTurns,
    stripEntryContextTag,
    type AiStudioTurn,
    type AiToolPillState,
} from '@/lib/aiStream';
import { buildJsonHeaders, cpFetch } from '@/lib/csrf';
import type {
    AiConversationDetailResponse,
    AiConversationSummaryDto,
    AiPendingApprovalDto,
} from '@/types/ai';

export interface AiEntryMutationEvent {
    tool: 'upsert_entry_draft' | 'delete_entry';
    targetId?: string;
    targetCollection?: string;
    targetSlug?: string;
    targetSite?: string;
}

export interface AiStudioEntryContext {
    entryId?: string | null;
    collection: string;
    collectionTitle: string;
    site: string;
    title: string;
    slug: string;
    currentData: Record<string, unknown>;
    bodyMarkdown?: string | null;
}

export interface UseAiStudioSessionOptions {
    cpPrefix: string;
    site: string;
    entryContext?: AiStudioEntryContext;
    onEntryMutated?: (mutations: AiEntryMutationEvent[]) => void;
}

export function extractMutationFromToolCall(
    name: string,
    args: Record<string, unknown>,
): AiEntryMutationEvent | null {
    if (name !== 'upsert_entry_draft' && name !== 'delete_entry') {
        return null;
    }
    return {
        tool: name,
        targetId:
            typeof args.id === 'string' && args.id.trim()
                ? args.id.trim()
                : typeof args.entry_id === 'string' && args.entry_id.trim()
                  ? args.entry_id.trim()
                  : undefined,
        targetCollection:
            typeof args.collection === 'string' && args.collection.trim()
                ? args.collection.trim()
                : undefined,
        targetSlug:
            typeof args.slug === 'string' && args.slug.trim() ? args.slug.trim() : undefined,
        targetSite:
            typeof args.site === 'string' && args.site.trim() ? args.site.trim() : undefined,
    };
}

export function useAiStudioSession({
    cpPrefix,
    site,
    entryContext,
    onEntryMutated,
}: UseAiStudioSessionOptions) {
    const cleanCpPrefix = cpPrefix.replace(/\/+$/, '');
    const baseApi = `${cleanCpPrefix}/api/ai`;

    const [conversations, setConversations] = React.useState<AiConversationSummaryDto[]>([]);
    const [loadingConversations, setLoadingConversations] = React.useState(false);
    const [activeConversationId, setActiveConversationId] = React.useState<string | null>(null);
    const [activeConversationSite, setActiveConversationSite] = React.useState<string | null>(null);
    const [activeConversationTitle, setActiveConversationTitle] =
        React.useState<string>('New conversation');
    const [turns, setTurns] = React.useState<AiStudioTurn[]>([]);
    const [pendingApprovals, setPendingApprovals] = React.useState<AiPendingApprovalDto[]>([]);
    const [stagedDecisions, setStagedDecisions] = React.useState<
        Record<string, AiApprovalDecisionPayload>
    >({});
    const [streaming, setStreaming] = React.useState(false);
    const [decidingApproval, setDecidingApproval] = React.useState(false);
    const [errorMessage, setErrorMessage] = React.useState<string | null>(null);
    const [inputText, setInputText] = React.useState('');

    const abortRef = React.useRef<AbortController | null>(null);
    const loadAbortRef = React.useRef<AbortController | null>(null);
    const sessionEpochRef = React.useRef(0);
    const turnSeqRef = React.useRef(1);
    const inFlightRef = React.useRef(false);
    const activeConversationIdRef = React.useRef<string | null>(null);
    activeConversationIdRef.current = activeConversationId;
    const onEntryMutatedRef = React.useRef(onEntryMutated);
    onEntryMutatedRef.current = onEntryMutated;

    const nextTurnId = React.useCallback((prefix: string) => {
        turnSeqRef.current += 1;
        return `${prefix}-${turnSeqRef.current}`;
    }, []);

    // Keep stagedDecisions pruned to the currently pending approval IDs.
    React.useEffect(() => {
        setStagedDecisions((prev) => {
            const validIds = new Set(pendingApprovals.map((a) => a.id));
            const next: Record<string, AiApprovalDecisionPayload> = {};
            let changed = false;
            for (const [id, dec] of Object.entries(prev)) {
                if (validIds.has(id)) {
                    next[id] = dec;
                } else {
                    changed = true;
                }
            }
            return changed ? next : prev;
        });
    }, [pendingApprovals]);

    const refreshConversations = React.useCallback(
        async (signal?: AbortSignal): Promise<AiConversationSummaryDto[] | null> => {
            setLoadingConversations(true);
            try {
                const resp = await fetch(`${baseApi}/conversations?per_page=25`, {
                    credentials: 'same-origin',
                    signal,
                    headers: {
                        Accept: 'application/json',
                        'X-Requested-With': 'XMLHttpRequest',
                    },
                });
                if (!resp.ok) return null;
                const body = (await resp.json().catch(() => ({}))) as {
                    conversations?: AiConversationSummaryDto[];
                };
                if (Array.isArray(body.conversations)) {
                    setConversations(body.conversations);
                    return body.conversations;
                }
                return null;
            } catch {
                return null;
            } finally {
                setLoadingConversations(false);
            }
        },
        [baseApi],
    );

    React.useEffect(() => {
        const controller = new AbortController();
        void refreshConversations(controller.signal);
        return () => {
            sessionEpochRef.current += 1;
            controller.abort();
            abortRef.current?.abort();
            loadAbortRef.current?.abort();
        };
    }, [refreshConversations]);

    const handleNewConversation = React.useCallback(() => {
        sessionEpochRef.current += 1;
        abortRef.current?.abort();
        abortRef.current = null;
        loadAbortRef.current?.abort();
        loadAbortRef.current = null;
        inFlightRef.current = false;
        setStreaming(false);
        setDecidingApproval(false);
        setActiveConversationId(null);
        setActiveConversationSite(null);
        setActiveConversationTitle('New conversation');
        setTurns([]);
        setPendingApprovals([]);
        setStagedDecisions({});
        setErrorMessage(null);
    }, []);

    const loadConversation = React.useCallback(
        async (convId: string, options?: { preserveErrorMessage?: string | null }) => {
            sessionEpochRef.current += 1;
            const epoch = sessionEpochRef.current;
            abortRef.current?.abort();
            abortRef.current = null;
            loadAbortRef.current?.abort();
            const controller = new AbortController();
            loadAbortRef.current = controller;
            inFlightRef.current = false;
            setStreaming(false);
            setDecidingApproval(false);
            setErrorMessage(options?.preserveErrorMessage ?? null);
            setStagedDecisions({});

            try {
                const resp = await fetch(
                    `${baseApi}/conversations/${encodeURIComponent(convId)}`,
                    {
                        credentials: 'same-origin',
                        signal: controller.signal,
                        headers: {
                            Accept: 'application/json',
                            'X-Requested-With': 'XMLHttpRequest',
                        },
                    },
                );
                if (sessionEpochRef.current !== epoch) return;
                if (!resp.ok) {
                    const errBody = (await resp.json().catch(() => ({}))) as { message?: string };
                    toast.error(errBody.message || 'Could not load conversation.');
                    return;
                }
                const detail = (await resp.json()) as AiConversationDetailResponse;
                if (sessionEpochRef.current !== epoch) return;
                const convSite =
                    typeof detail.conversation.meta?.site === 'string' &&
                    detail.conversation.meta.site.trim()
                        ? detail.conversation.meta.site.trim()
                        : null;
                setActiveConversationId(detail.conversation.id);
                setActiveConversationSite(convSite);
                setActiveConversationTitle(
                    stripEntryContextTag(detail.conversation.title || 'Conversation') ||
                        'Conversation',
                );
                setTurns(hydrateConversationTurns(detail.messages ?? []));
                setPendingApprovals(detail.pendingApprovals ?? []);
            } catch (err) {
                if (err instanceof DOMException && err.name === 'AbortError') return;
                if (sessionEpochRef.current === epoch) {
                    toast.error('Network error while loading conversation.');
                }
            } finally {
                if (loadAbortRef.current === controller) {
                    loadAbortRef.current = null;
                }
            }
        },
        [baseApi],
    );

    const handleDeleteConversation = React.useCallback(
        async (convId: string, title: string): Promise<boolean> => {
            if (activeConversationIdRef.current === convId) {
                // Invalidate in-flight SSE/load callbacks and release any approval/stream lock
                // first so DELETE never races `ConversationStreamLock` or deadlocks `decidingApproval`.
                sessionEpochRef.current += 1;
                abortRef.current?.abort();
                abortRef.current = null;
                loadAbortRef.current?.abort();
                loadAbortRef.current = null;
                setStreaming(false);
                setDecidingApproval(false);
                inFlightRef.current = false;
            }
            try {
                const resp = await cpFetch(
                    `${baseApi}/conversations/${encodeURIComponent(convId)}`,
                    {
                        method: 'DELETE',
                        credentials: 'same-origin',
                        headers: buildJsonHeaders(),
                    },
                    { cpPrefix: cleanCpPrefix },
                );
                if (!resp.ok) {
                    const body = (await resp.json().catch(() => ({}))) as { message?: string };
                    toast.error(body.message || 'Could not delete conversation.');
                    return false;
                }
                setConversations((prev) => prev.filter((c) => c.id !== convId));
                if (activeConversationIdRef.current === convId) {
                    handleNewConversation();
                }
                toast.success(`Deleted "${title}".`);
                return true;
            } catch {
                toast.error('Network error while deleting conversation.');
                return false;
            }
        },
        [baseApi, cleanCpPrefix, handleNewConversation],
    );

    const streamTurnFromResponse = React.useCallback(
        async (
            response: Response,
            assistantTurnId: string,
            epoch: number,
            signal: AbortSignal,
            initialToolArgsById?: ReadonlyMap<string, { name: string; args: Record<string, unknown> }>,
        ): Promise<{
            streamErrored: boolean;
            anyToolFailed: boolean;
            runHalted: boolean;
            errorDetail: string | null;
        }> => {
            let finishedConversationId: string | null = null;
            let streamErrored = false;
            let anyToolFailed = false;
            let runHalted = false;
            let errorDetail: string | null = null;
            const callArgsById = new Map<string, { name: string; args: Record<string, unknown> }>(
                initialToolArgsById ?? [],
            );
            const mutations: AiEntryMutationEvent[] = [];

            await consumeAiSseResponse(response, {
                onTextStart: () => {
                    if (sessionEpochRef.current !== epoch) return;
                    setTurns((prev) =>
                        prev.map((turn) =>
                            turn.id === assistantTurnId && turn.text.trim().length > 0
                                ? { ...turn, text: `${turn.text}\n\n` }
                                : turn,
                        ),
                    );
                },
                onTextDelta: (delta) => {
                    if (sessionEpochRef.current !== epoch) return;
                    setTurns((prev) =>
                        prev.map((turn) =>
                            turn.id === assistantTurnId
                                ? { ...turn, text: `${turn.text}${delta}` }
                                : turn,
                        ),
                    );
                },
                onToolCall: (call) => {
                    callArgsById.set(call.id, { name: call.name, args: call.arguments });
                    if (sessionEpochRef.current !== epoch) return;
                    const pill: AiToolPillState = {
                        id: call.id,
                        name: call.name,
                        status: 'running',
                        summary: 'running…',
                    };
                    setTurns((prev) =>
                        prev.map((turn) => {
                            if (turn.id !== assistantTurnId) return turn;
                            const exists = turn.tools.some((t) => t.id === call.id);
                            return {
                                ...turn,
                                tools: exists
                                    ? turn.tools.map((t) => (t.id === call.id ? pill : t))
                                    : [...turn.tools, pill],
                            };
                        }),
                    );
                },
                onToolResult: ({ id, name, summary, preliminary, failed, denied }) => {
                    if (!preliminary && failed) {
                        anyToolFailed = true;
                    }
                    if (
                        !preliminary &&
                        !failed &&
                        !denied &&
                        (name === 'upsert_entry_draft' || name === 'delete_entry')
                    ) {
                        const recorded = callArgsById.get(id);
                        const mut = extractMutationFromToolCall(name, recorded?.args ?? {});
                        if (mut) mutations.push(mut);
                    }
                    if (sessionEpochRef.current !== epoch) return;
                    const nextStatus: AiToolPillState['status'] = preliminary
                        ? 'running'
                        : denied
                          ? 'denied'
                          : failed
                            ? 'error'
                            : 'done';
                    setTurns((prev) =>
                        prev.map((turn) => {
                            if (turn.id !== assistantTurnId) return turn;
                            const exists = turn.tools.some((t) => t.id === id);
                            const nextPill: AiToolPillState = {
                                id,
                                name,
                                status: nextStatus,
                                summary,
                            };
                            return {
                                ...turn,
                                tools: exists
                                    ? turn.tools.map((t) => (t.id === id ? nextPill : t))
                                    : [...turn.tools, nextPill],
                            };
                        }),
                    );
                },
                onToolInputError: ({ id, name, message }) => {
                    anyToolFailed = true;
                    errorDetail = message;
                    if (sessionEpochRef.current !== epoch) return;
                    setErrorMessage(message);
                    if (id || name) {
                        const pillId = id || `${name ?? 'tool'}-input-error`;
                        const pillName = name || 'tool';
                        setTurns((prev) =>
                            prev.map((turn) =>
                                turn.id === assistantTurnId
                                    ? {
                                          ...turn,
                                          tools: [
                                              ...turn.tools.filter((t) => t.id !== pillId),
                                              {
                                                  id: pillId,
                                                  name: pillName,
                                                  status: 'error',
                                                  summary: 'invalid args',
                                              },
                                          ],
                                      }
                                    : turn,
                            ),
                        );
                    }
                },
                onApprovalRequest: (approvals) => {
                    if (sessionEpochRef.current !== epoch) return;
                    for (const a of approvals) {
                        callArgsById.set(a.id, { name: a.tool, args: a.arguments });
                    }
                    setPendingApprovals(approvals);
                },
                onError: (message) => {
                    streamErrored = true;
                    errorDetail = message;
                    if (sessionEpochRef.current !== epoch) return;
                    setErrorMessage(message);
                    toast.error(message);
                },
                onFinished: (payload) => {
                    if (typeof payload.conversation_id === 'string' && payload.conversation_id) {
                        finishedConversationId = payload.conversation_id;
                    } else if (
                        typeof payload.conversationId === 'string' &&
                        payload.conversationId
                    ) {
                        finishedConversationId = payload.conversationId;
                    }
                    if (sessionEpochRef.current !== epoch) return;

                    // Bind conversation ID immediately on stream_end/finished so approval handoff
                    // never depends on a secondary list fetch succeeding.
                    if (finishedConversationId) {
                        setActiveConversationId(finishedConversationId);
                    }

                    const stoppedBy =
                        typeof payload.stopped_by === 'string'
                            ? payload.stopped_by
                            : typeof payload.stoppedBy === 'string'
                              ? payload.stoppedBy
                              : null;
                    const finishReason =
                        typeof payload.finish_reason === 'string'
                            ? payload.finish_reason
                            : typeof payload.finishReason === 'string'
                              ? payload.finishReason
                              : null;
                    const finalOutput =
                        typeof payload.output === 'string'
                            ? payload.output
                            : typeof payload.text === 'string'
                              ? payload.text
                              : null;
                    const haltedWithoutCompletion =
                        !finalOutput?.trim() ||
                        finishReason === 'tool_calls' ||
                        finishReason === 'continue';

                    let haltMessage: string | null = null;
                    if (stoppedBy === 'middleware') {
                        haltMessage =
                            'AI Studio paused because the daily token budget was reached.';
                    } else if (stoppedBy === 'max_steps' && haltedWithoutCompletion) {
                        haltMessage =
                            'AI Studio paused because the maximum step limit was reached.';
                    } else if (stoppedBy === 'stop_condition' && haltedWithoutCompletion) {
                        haltMessage =
                            'AI Studio paused because the run step limit or token budget was reached.';
                    }
                    if (haltMessage) {
                        runHalted = true;
                        errorDetail = haltMessage;
                        setErrorMessage(haltMessage);
                        toast.error(haltMessage);
                    }

                    setTurns((prev) =>
                        prev.map((turn) => {
                            if (turn.id !== assistantTurnId) return turn;
                            return {
                                ...turn,
                                text: turn.text || finalOutput || '',
                                streaming: false,
                            };
                        }),
                    );
                },
            });

            if (sessionEpochRef.current !== epoch) {
                return { streamErrored, anyToolFailed, runHalted, errorDetail };
            }

            setTurns((prev) =>
                prev.map((turn) =>
                    turn.id === assistantTurnId ? { ...turn, streaming: false } : turn,
                ),
            );

            // Refresh conversation list using the shared helper + request AbortSignal.
            // Never fall back to `conversations[0]?.id` if `finishedConversationId` is absent.
            const updatedList = await refreshConversations(signal);
            if (sessionEpochRef.current !== epoch) {
                return { streamErrored, anyToolFailed, runHalted, errorDetail };
            }

            const targetId = finishedConversationId ?? activeConversationIdRef.current;
            if (targetId && updatedList) {
                const match = updatedList.find((c) => c.id === targetId);
                if (match?.title) {
                    setActiveConversationTitle(stripEntryContextTag(match.title) || match.title);
                }
            }

            if (mutations.length > 0 && onEntryMutatedRef.current) {
                onEntryMutatedRef.current(mutations);
            }

            return { streamErrored, anyToolFailed, runHalted, errorDetail };
        },
        [refreshConversations],
    );

    const handleSendMessage = React.useCallback(
        async (overrideMessage?: string) => {
            const rawText = (overrideMessage ?? inputText).trim();
            if (!rawText || inFlightRef.current || streaming || pendingApprovals.length > 0) {
                return;
            }

            inFlightRef.current = true;
            const epoch = sessionEpochRef.current;
            setErrorMessage(null);
            setInputText('');

            const userTurnId = nextTurnId('user');
            const assistantTurnId = nextTurnId('asst');

            setTurns((prev) => [
                ...prev,
                { id: userTurnId, role: 'user', text: rawText, tools: [] },
                { id: assistantTurnId, role: 'assistant', text: '', tools: [], streaming: true },
            ]);

            // Append entry context AFTER the user prompt so `ensure_conversation` titles the thread
            // with the human question instead of `[Open entry: collection="..."`.
            const messagePayload =
                !activeConversationIdRef.current && entryContext?.entryId
                    ? `${rawText}\n\n[Open entry: collection="${entryContext.collection}", id="${entryContext.entryId}", slug="${entryContext.slug}", site="${entryContext.site}"]`
                    : rawText;

            const controller = new AbortController();
            abortRef.current = controller;
            setStreaming(true);

            try {
                const resp = await cpFetch(
                    `${baseApi}/chat?protocol=default`,
                    {
                        method: 'POST',
                        credentials: 'same-origin',
                        headers: buildJsonHeaders(),
                        signal: controller.signal,
                        body: JSON.stringify({
                            message: messagePayload,
                            conversationId: activeConversationIdRef.current ?? undefined,
                            site,
                        }),
                    },
                    { cpPrefix: cleanCpPrefix },
                );

                if (sessionEpochRef.current !== epoch) return;

                if (!resp.ok) {
                    const errBody = (await resp.json().catch(() => ({}))) as {
                        error?: string;
                        message?: string;
                    };
                    if (sessionEpochRef.current !== epoch) return;
                    const msg = errBody.message || `AI Studio request failed (${resp.status}).`;
                    setErrorMessage(msg);
                    setTurns((prev) =>
                        prev.filter((t) => t.id !== userTurnId && t.id !== assistantTurnId),
                    );
                    setInputText((cur) => (cur ? cur : rawText));
                    toast.error(msg);

                    const currentConvId = activeConversationIdRef.current;
                    if (
                        resp.status === 409 &&
                        errBody.error === 'approval_required' &&
                        currentConvId
                    ) {
                        abortRef.current = null;
                        inFlightRef.current = false;
                        setStreaming(false);
                        await loadConversation(currentConvId, { preserveErrorMessage: msg });
                    }
                    return;
                }

                setActiveConversationSite(site);
                if (!activeConversationIdRef.current) {
                    setActiveConversationTitle(
                        rawText.length > 44 ? `${rawText.slice(0, 41)}…` : rawText,
                    );
                }

                await streamTurnFromResponse(resp, assistantTurnId, epoch, controller.signal);
            } catch (err) {
                if (sessionEpochRef.current !== epoch) return;
                if (err instanceof DOMException && err.name === 'AbortError') {
                    setTurns((prev) =>
                        prev.map((t) =>
                            t.id === assistantTurnId ? { ...t, streaming: false } : t,
                        ),
                    );
                    return;
                }
                const msg =
                    err instanceof Error ? err.message : 'Network error during AI Studio chat.';
                setErrorMessage(msg);
                setTurns((prev) =>
                    prev.map((t) =>
                        t.id === assistantTurnId ? { ...t, streaming: false } : t,
                    ),
                );
                toast.error(msg);
            } finally {
                if (abortRef.current === controller) {
                    abortRef.current = null;
                    inFlightRef.current = false;
                    setStreaming(false);
                }
            }
        },
        [
            baseApi,
            cleanCpPrefix,
            entryContext,
            inputText,
            loadConversation,
            nextTurnId,
            pendingApprovals.length,
            site,
            streamTurnFromResponse,
            streaming,
        ],
    );

    const submitApprovalDecisions = React.useCallback(
        async (decisionsById: Record<string, AiApprovalDecisionPayload>) => {
            const convId = activeConversationIdRef.current;
            if (!convId) {
                toast.error('Conversation context is not ready yet.');
                return;
            }
            if (inFlightRef.current || decidingApproval || streaming) {
                return;
            }

            inFlightRef.current = true;
            const epoch = sessionEpochRef.current;
            setDecidingApproval(true);
            setErrorMessage(null);
            const assistantTurnId = nextTurnId('asst-resume');
            setTurns((prev) => [
                ...prev,
                { id: assistantTurnId, role: 'assistant', text: '', tools: [], streaming: true },
            ]);

            // Preserve pending call arguments so `onToolResult` knows which entry was mutated.
            const callArgsMap = new Map<string, { name: string; args: Record<string, unknown> }>();
            for (const approval of pendingApprovals) {
                const dec = decisionsById[approval.id];
                const effectiveArgs =
                    dec?.action === 'edit' && dec.arguments ? dec.arguments : approval.arguments;
                callArgsMap.set(approval.id, { name: approval.tool, args: effectiveArgs });
            }

            const controller = new AbortController();
            abortRef.current = controller;
            setStreaming(true);

            // Omit `site` when resuming a conversation loaded from another site so backend uses
            // `meta.site` instead of rejecting with `409 site_mismatch`.
            const requestBody: Record<string, unknown> = { byId: decisionsById };
            if (!activeConversationSite || activeConversationSite === site) {
                requestBody.site = activeConversationSite ?? site;
            }

            try {
                const resp = await cpFetch(
                    `${baseApi}/conversations/${encodeURIComponent(convId)}/approvals?protocol=default`,
                    {
                        method: 'POST',
                        credentials: 'same-origin',
                        headers: buildJsonHeaders(),
                        signal: controller.signal,
                        body: JSON.stringify(requestBody),
                    },
                    { cpPrefix: cleanCpPrefix },
                );

                if (sessionEpochRef.current !== epoch) return;

                if (!resp.ok) {
                    const errBody = (await resp.json().catch(() => ({}))) as {
                        error?: string;
                        message?: string;
                    };
                    if (sessionEpochRef.current !== epoch) return;
                    const msg = errBody.message || `Approval request failed (${resp.status}).`;
                    setErrorMessage(msg);
                    setTurns((prev) => prev.filter((t) => t.id !== assistantTurnId));
                    toast.error(msg);

                    if (resp.status === 409 && errBody.error === 'approval_mismatch') {
                        abortRef.current = null;
                        inFlightRef.current = false;
                        setDecidingApproval(false);
                        setStreaming(false);
                        await loadConversation(convId, { preserveErrorMessage: msg });
                    }
                    return;
                }

                const decidedIds = new Set(Object.keys(decisionsById));
                setPendingApprovals((prev) => prev.filter((a) => !decidedIds.has(a.id)));
                setStagedDecisions({});

                const outcome = await streamTurnFromResponse(
                    resp,
                    assistantTurnId,
                    epoch,
                    controller.signal,
                    callArgsMap,
                );
                if (sessionEpochRef.current !== epoch) return;

                if (!outcome.streamErrored && !outcome.runHalted) {
                    const allRejected = Object.values(decisionsById).every(
                        (d) => d.action === 'reject',
                    );
                    if (outcome.anyToolFailed) {
                        toast.error(
                            outcome.errorDetail ||
                                'Approved tool action failed during execution. Check tool details above.',
                        );
                    } else if (allRejected) {
                        toast('Rejected proposed tool action.');
                    } else {
                        toast.success('Approved and applied tool action.');
                    }
                }
            } catch (err) {
                if (sessionEpochRef.current !== epoch) return;
                if (!(err instanceof DOMException && err.name === 'AbortError')) {
                    const msg = err instanceof Error ? err.message : 'Failed to submit approval.';
                    setErrorMessage(msg);
                    toast.error(msg);
                }
                setTurns((prev) =>
                    prev.map((t) =>
                        t.id === assistantTurnId ? { ...t, streaming: false } : t,
                    ),
                );
            } finally {
                if (abortRef.current === controller) {
                    abortRef.current = null;
                    inFlightRef.current = false;
                    setDecidingApproval(false);
                    setStreaming(false);
                }
            }
        },
        [
            activeConversationSite,
            baseApi,
            cleanCpPrefix,
            decidingApproval,
            loadConversation,
            nextTurnId,
            pendingApprovals,
            site,
            streamTurnFromResponse,
            streaming,
        ],
    );

    const handleCardDecision = React.useCallback(
        async (callId: string, decision: AiApprovalDecisionPayload) => {
            if (pendingApprovals.length <= 1) {
                await submitApprovalDecisions({ [callId]: decision });
                return;
            }
            setStagedDecisions((prev) => ({ ...prev, [callId]: decision }));
        },
        [pendingApprovals.length, submitApprovalDecisions],
    );

    const handleApproveAllPending = React.useCallback(async () => {
        const all: Record<string, AiApprovalDecisionPayload> = {};
        for (const a of pendingApprovals) {
            all[a.id] = stagedDecisions[a.id] ?? { action: 'approve' };
        }
        await submitApprovalDecisions(all);
    }, [pendingApprovals, stagedDecisions, submitApprovalDecisions]);

    const handleRejectAllPending = React.useCallback(async () => {
        const all: Record<string, AiApprovalDecisionPayload> = {};
        for (const a of pendingApprovals) {
            all[a.id] = { action: 'reject' };
        }
        await submitApprovalDecisions(all);
    }, [pendingApprovals, submitApprovalDecisions]);

    const handleSubmitStagedBatch = React.useCallback(async () => {
        if (pendingApprovals.some((a) => !stagedDecisions[a.id])) {
            toast.error('Choose an action for every pending tool call before submitting.');
            return;
        }
        const byId: Record<string, AiApprovalDecisionPayload> = {};
        for (const a of pendingApprovals) {
            byId[a.id] = stagedDecisions[a.id];
        }
        await submitApprovalDecisions(byId);
    }, [pendingApprovals, stagedDecisions, submitApprovalDecisions]);

    const stopStreaming = React.useCallback(() => {
        abortRef.current?.abort();
    }, []);

    return {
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
    };
}
