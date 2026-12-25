/**
 * Native SSE stream parser and conversation message normalizer for Stoke's built-in
 * `laravel::ai` Control Panel Studio endpoints (`POST /cp/api/ai/chat` and
 * `POST /cp/api/ai/conversations/{id}/approvals`).
 */

import type {
    AiConversationMessageDto,
    AiPendingApprovalDto,
} from '@/types/ai';

export interface AiToolPillState {
    id: string;
    name: string;
    status: 'running' | 'done' | 'error' | 'denied';
    summary: string;
}

export interface AiStudioTurn {
    id: string;
    role: 'user' | 'assistant';
    text: string;
    tools: AiToolPillState[];
    streaming?: boolean;
}

export interface ParsedSseFrame {
    event: string;
    data: string;
    json: Record<string, unknown> | null;
}

export interface StreamAiCallbacks {
    onStreamStart?: (data: { invocationId?: string; provider?: string; model?: string }) => void;
    onTextStart?: () => void;
    onTextDelta?: (delta: string) => void;
    onToolCall?: (call: { id: string; name: string; arguments: Record<string, unknown> }) => void;
    onToolResult?: (payload: {
        id: string;
        name: string;
        summary: string;
        preliminary: boolean;
        failed: boolean;
        denied: boolean;
    }) => void;
    onToolInputError?: (payload: { id?: string; name?: string; message: string }) => void;
    onApprovalRequest?: (approvals: AiPendingApprovalDto[]) => void;
    onError?: (message: string) => void;
    onFinished?: (response: Record<string, unknown>) => void;
}

/**
 * Extracts a concise single-line summary from a `laravel::ai` `ToolOutput` JSON object
 * (`{ kind: "text" | "json" | "content", value: ... }`) for mono tool pills (`frame:xe05r5do3d`).
 */
export function summarizeToolOutput(toolName: string, output: unknown, failed?: boolean, denied?: boolean): string {
    if (denied) return 'rejected';
    if (failed) return 'failed';

    let rawValue: unknown = output;
    if (output && typeof output === 'object' && 'kind' in output && 'value' in output) {
        rawValue = (output as { value: unknown }).value;
    }

    if (typeof rawValue === 'string') {
        const trimmed = rawValue.trim();
        if (!trimmed) return 'done';
        if (trimmed.startsWith('{')) {
            try {
                rawValue = JSON.parse(trimmed);
            } catch {
                return trimmed.length > 64 ? `${trimmed.slice(0, 61)}…` : trimmed;
            }
        } else {
            return trimmed.length > 64 ? `${trimmed.slice(0, 61)}…` : trimmed;
        }
    }

    if (rawValue && typeof rawValue === 'object' && !Array.isArray(rawValue)) {
        const obj = rawValue as Record<string, unknown>;
        if (typeof obj.message === 'string' && obj.message.trim()) {
            const msg = obj.message.trim();
            return msg.length > 64 ? `${msg.slice(0, 61)}…` : msg;
        }
        if (toolName === 'check_broken_links') {
            const broken =
                typeof obj.broken_link_count === 'number'
                    ? obj.broken_link_count
                    : typeof obj.broken_count === 'number'
                      ? obj.broken_count
                      : Array.isArray(obj.broken_links)
                        ? obj.broken_links.length
                        : null;
            if (broken !== null) return `${broken} broken`;
        }
        if (toolName === 'search_content') {
            const hits = Array.isArray(obj.hits)
                ? obj.hits.length
                : typeof obj.total === 'number'
                  ? obj.total
                  : null;
            if (hits !== null) {
                return `${hits} related ${hits === 1 ? 'entry' : 'entries'}`;
            }
        }
        if (toolName === 'validate_project') {
            const errs = typeof obj.error_count === 'number' ? obj.error_count : null;
            if (errs !== null) return `${errs} ${errs === 1 ? 'error' : 'errors'}`;
        }
        if (Array.isArray(obj.entries)) {
            return `${obj.entries.length} ${obj.entries.length === 1 ? 'entry' : 'entries'}`;
        }
        if (Array.isArray(obj.assets)) {
            return `${obj.assets.length} ${obj.assets.length === 1 ? 'asset' : 'assets'}`;
        }
        if (Array.isArray(obj.collections)) {
            return `${obj.collections.length} ${obj.collections.length === 1 ? 'collection' : 'collections'}`;
        }
        if (typeof obj.count === 'number') {
            return `${obj.count} ${obj.count === 1 ? 'item' : 'items'}`;
        }
        if (typeof obj.status === 'string') {
            return obj.status;
        }
    }

    return 'done';
}

/**
 * Parses a raw SSE block (`event: ...\ndata: ...`) into a structured [`ParsedSseFrame`].
 */
export function parseSseBlock(rawBlock: string): ParsedSseFrame | null {
    const lines = rawBlock.split(/\r?\n/);
    let eventName = 'message';
    const dataLines: string[] = [];

    for (const line of lines) {
        if (!line || line.startsWith(':')) continue;
        if (line.startsWith('event:')) {
            eventName = line.slice('event:'.length).trim() || 'message';
        } else if (line.startsWith('data:')) {
            const val = line.slice('data:'.length);
            dataLines.push(val.startsWith(' ') ? val.slice(1) : val);
        }
    }

    if (dataLines.length === 0) return null;
    const data = dataLines.join('\n');
    let json: Record<string, unknown> | null = null;
    if (data && data !== '[DONE]') {
        try {
            const parsed: unknown = JSON.parse(data);
            if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
                json = parsed as Record<string, unknown>;
            }
        } catch {
            // Non-JSON payload; preserve raw `data`.
        }
    }

    return { event: eventName, data, json };
}

/**
 * Dispatches one [`ParsedSseFrame`] emitted by `laravel::ai::Stream` (default SSE format).
 */
export function dispatchSseFrame(frame: ParsedSseFrame, callbacks: StreamAiCallbacks): void {
    const payload = frame.json;
    const eventType =
        (payload && typeof payload.type === 'string' ? payload.type : null) ?? frame.event;

    if (eventType === 'stream_start' && payload) {
        callbacks.onStreamStart?.({
            invocationId:
                typeof payload.invocation_id === 'string' ? payload.invocation_id : undefined,
            provider: typeof payload.provider === 'string' ? payload.provider : undefined,
            model: typeof payload.model === 'string' ? payload.model : undefined,
        });
        return;
    }

    if (eventType === 'text_start') {
        callbacks.onTextStart?.();
        return;
    }

    if (eventType === 'text_delta' && payload && typeof payload.delta === 'string') {
        callbacks.onTextDelta?.(payload.delta);
        return;
    }

    if (eventType === 'tool_call' && payload) {
        const id = typeof payload.id === 'string' ? payload.id : '';
        const name = typeof payload.name === 'string' ? payload.name : 'tool';
        const args =
            payload.arguments && typeof payload.arguments === 'object' && !Array.isArray(payload.arguments)
                ? (payload.arguments as Record<string, unknown>)
                : {};
        if (id) {
            callbacks.onToolCall?.({ id, name, arguments: args });
        }
        return;
    }

    if (eventType === 'tool_result' && payload) {
        const resultObj =
            payload.result && typeof payload.result === 'object'
                ? (payload.result as Record<string, unknown>)
                : payload;
        const id = typeof resultObj.id === 'string' ? resultObj.id : '';
        const name = typeof resultObj.name === 'string' ? resultObj.name : 'tool';
        const preliminary = Boolean(payload.preliminary);
        const failed = Boolean(resultObj.failed);
        const denied = Boolean(resultObj.denied);
        const summary = summarizeToolOutput(name, resultObj.output, failed, denied);
        if (id || name) {
            callbacks.onToolResult?.({
                id: id || `${name}-progress`,
                name,
                summary,
                preliminary,
                failed,
                denied,
            });
        }
        return;
    }

    if (eventType === 'tool_approval_request' && payload) {
        const rawList = Array.isArray(payload.pending_approvals)
            ? payload.pending_approvals
            : Array.isArray(payload.pendingApprovals)
              ? payload.pendingApprovals
              : [];
        const approvals: AiPendingApprovalDto[] = rawList
            .filter((item): item is Record<string, unknown> => Boolean(item && typeof item === 'object'))
            .map((item) => ({
                id: typeof item.id === 'string' ? item.id : '',
                tool: typeof item.tool === 'string' ? item.tool : 'tool',
                arguments:
                    item.arguments && typeof item.arguments === 'object' && !Array.isArray(item.arguments)
                        ? (item.arguments as Record<string, unknown>)
                        : {},
                reason: typeof item.reason === 'string' ? item.reason : null,
            }))
            .filter((item) => item.id.length > 0);
        if (approvals.length > 0) {
            callbacks.onApprovalRequest?.(approvals);
        }
        return;
    }

    if (eventType === 'tool_input_error') {
        const message =
            payload && typeof payload.error === 'string' && payload.error.trim()
                ? payload.error.trim()
                : payload && typeof payload.message === 'string' && payload.message.trim()
                  ? payload.message.trim()
                  : 'Tool arguments were truncated or invalid.';
        const toolName =
            payload && typeof payload.tool_name === 'string' && payload.tool_name.trim()
                ? payload.tool_name.trim()
                : payload && typeof payload.name === 'string' && payload.name.trim()
                  ? payload.name.trim()
                  : undefined;
        const callId =
            payload && typeof payload.id === 'string' && payload.id.trim()
                ? payload.id
                : payload && typeof payload.tool_call_id === 'string' && payload.tool_call_id.trim()
                  ? payload.tool_call_id
                  : undefined;
        callbacks.onToolInputError?.({
            id: callId,
            name: toolName,
            message,
        });
        return;
    }

    if (eventType === 'error') {
        const message =
            payload && typeof payload.message === 'string' && payload.message.trim()
                ? payload.message.trim()
                : frame.data.trim() || 'An unexpected AI streaming error occurred.';
        callbacks.onError?.(message);
        return;
    }

    if ((eventType === 'stream_end' || eventType === 'finished') && payload) {
        callbacks.onFinished?.(payload);
    }
}

const SSE_DELIMITER_RE = /\r\n\r\n|\n\n|\r\r|\r\n\n|\n\r\n/;

function drainSseBuffer(
    buffer: string,
    callbacks: StreamAiCallbacks,
    finalFlush: boolean,
): string {
    let remaining = buffer;
    let match = SSE_DELIMITER_RE.exec(remaining);
    while (match !== null) {
        const block = remaining.slice(0, match.index);
        remaining = remaining.slice(match.index + match[0].length);
        const frame = parseSseBlock(block);
        if (frame) dispatchSseFrame(frame, callbacks);
        match = SSE_DELIMITER_RE.exec(remaining);
    }
    if (finalFlush && remaining.trim()) {
        const frame = parseSseBlock(remaining);
        if (frame) dispatchSseFrame(frame, callbacks);
        return '';
    }
    return remaining;
}

/**
 * Reads an HTTP `Response` carrying `text/event-stream` incrementally and invokes `callbacks`
 * for each `laravel::ai` SSE frame. Falls back gracefully to `.text()` in environments without
 * `ReadableStream` (e.g. JSDOM tests).
 */
export async function consumeAiSseResponse(
    response: Response,
    callbacks: StreamAiCallbacks,
): Promise<void> {
    if (!response.body || typeof response.body.getReader !== 'function') {
        const fullText = await response.text();
        drainSseBuffer(fullText, callbacks, true);
        return;
    }

    const reader = response.body.getReader();
    const decoder = new TextDecoder();
    let buffer = '';

    try {
        while (true) {
            const { value, done } = await reader.read();
            if (done) break;
            buffer += decoder.decode(value, { stream: true });
            buffer = drainSseBuffer(buffer, callbacks, false);
        }
        buffer += decoder.decode();
        drainSseBuffer(buffer, callbacks, true);
    } catch (err) {
        await reader.cancel().catch(() => {});
        throw err;
    } finally {
        reader.releaseLock();
    }
}

const ENTRY_CONTEXT_MARKER_RE = /\n?\n?\[Open entry:[^\]]*(?:\]|$)\n?\n?/g;

/**
 * Strips machine-appended `[Open entry: ...]` context tags from stored user prompts so
 * conversation bubbles and dropdown titles display the human prompt cleanly.
 */
export function stripEntryContextTag(text: string): string {
    return text.replace(ENTRY_CONTEXT_MARKER_RE, '\n\n').trim();
}

/**
 * Converts persisted `agent_conversation_messages` from `GET /cp/api/ai/conversations/{id}`
 * into visual chat turns pairing assistant text with completed tool pills.
 */
export function hydrateConversationTurns(messages: readonly AiConversationMessageDto[]): AiStudioTurn[] {
    const turns: AiStudioTurn[] = [];
    const pendingToolMap = new Map<string, AiToolPillState>();

    for (const msg of messages) {
        if (msg.role === 'user') {
            turns.push({
                id: `msg-${msg.id}`,
                role: 'user',
                text: stripEntryContextTag(msg.content),
                tools: [],
            });
            continue;
        }

        if (msg.role === 'tool') {
            const parts = msg.payload?.content ?? [];
            for (const part of parts) {
                if (part.type === 'tool_result' && part.id) {
                    const existing = pendingToolMap.get(part.id);
                    const name = part.name ?? existing?.name ?? 'tool';
                    const summary = summarizeToolOutput(name, part.output, part.failed, part.denied);
                    const status: AiToolPillState['status'] = part.denied
                        ? 'denied'
                        : part.failed
                          ? 'error'
                          : 'done';
                    if (existing) {
                        existing.status = status;
                        existing.summary = summary;
                    } else {
                        const lastAssistant = [...turns].reverse().find((t) => t.role === 'assistant');
                        if (lastAssistant) {
                            lastAssistant.tools.push({ id: part.id, name, status, summary });
                        }
                    }
                }
            }
            continue;
        }

        if (msg.role === 'assistant') {
            const parts = msg.payload?.content ?? [];
            const toolCalls: AiToolPillState[] = [];
            for (const part of parts) {
                if (part.type === 'tool_call' && part.id && part.name) {
                    const pill: AiToolPillState = {
                        id: part.id,
                        name: part.name,
                        status: msg.status === 'awaiting_approval' ? 'running' : 'done',
                        summary: msg.status === 'awaiting_approval' ? 'awaiting approval' : 'done',
                    };
                    toolCalls.push(pill);
                    pendingToolMap.set(part.id, pill);
                }
            }

            // Merge consecutive assistant tool steps into the same visual assistant turn when
            // they belong to the same reply sequence after a user turn.
            const prev = turns[turns.length - 1];
            if (prev && prev.role === 'assistant') {
                prev.tools.push(...toolCalls);
                if (msg.content.trim()) {
                    prev.text = prev.text ? `${prev.text}\n\n${msg.content}` : msg.content;
                }
            } else {
                turns.push({
                    id: `msg-${msg.id}`,
                    role: 'assistant',
                    text: msg.content,
                    tools: toolCalls,
                });
            }
        }
    }

    return turns;
}
