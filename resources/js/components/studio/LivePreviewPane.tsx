import * as React from 'react';
import {
    AlertCircle,
    Check,
    Copy,
    ExternalLink,
    Info,
    Monitor,
    MousePointerClick,
    RotateCw,
    Smartphone,
    Tablet,
    Unplug,
    X,
} from 'lucide-react';
import { toast } from 'sonner';
import { PreviewClickToEditOverlay } from '@/components/studio/PreviewClickToEditOverlay';
import { Button } from '@/components/ui/button';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import {
    buildCsrfHeaders,
    buildJsonHeaders,
    cpFetch,
    isCsrfMismatchResponse,
    notifyCsrfMismatchToast,
    resolveCpPrefixFromDom,
} from '@/lib/csrf';
import {
    getRealtimeEcho,
    getRealtimeSocketId,
    shouldUsePollingFallback,
    STOKE_EVENTS,
    useRealtimeEcho,
    useRealtimeStatus,
    type RealtimeStatus,
} from '@/lib/echo';
import type {
    BlockQuickAction,
    PreviewReferencedEntry,
    PreviewSelectionOrigin,
    PreviewTarget,
    ResolvedPreviewBlock,
} from '@/lib/previewClickToEdit';
import { morphPreviewIframe } from '@/lib/previewMorph';
import { cn } from '@/lib/utils';
import type { ResolvedBlueprintDef } from '@/types/blueprint';

export const CLICK_TO_EDIT_STORAGE_KEY = 'stoke-preview-click-to-edit';
const CLICK_TO_EDIT_HELPER_SNIPPET = "{{ stoke_field('title') }}";

export type PreviewViewport = 'desktop' | 'tablet' | 'mobile';

export interface PreviewWarningDto {
    fieldPath?: string | null;
    rule: string;
    message: string;
}

export interface PreviewRenderErrorDto {
    template?: string | null;
    line?: number | null;
    message: string;
    occurredAt: string;
}

export interface PreviewSessionState {
    token: string;
    previewUrl: string;
    channel: string;
    collection: string;
    entryId?: string | null;
    site: string;
    uri?: string | null;
    version: number;
    lastGoodVersion: number;
    renderUs: number;
    hasErrors: boolean;
    hasRenderError: boolean;
    hasLastGoodHtml: boolean;
    layoutSignature: string;
    warnings: PreviewWarningDto[];
    renderError?: PreviewRenderErrorDto | null;
    isUnsavedOverlay: boolean;
    referencedEntries?: PreviewReferencedEntry[];
    updatedAt: string;
    lastGoodAt?: string | null;
}

interface PreviewUpdatedEventPayload {
    token: string;
    version: number;
    renderUs: number;
    hasErrors: boolean;
    updatedAt: string;
}

export interface LivePreviewPaneProps {
    collection: string;
    entryId?: string | null;
    site: string;
    blueprint: string;
    slug: string;
    status: string;
    publishedAt: string | null;
    originId?: string | null;
    data: Record<string, unknown>;
    bodyMarkdown: string;
    isDirty: boolean;
    fallbackUri?: string | null;
    cpPrefix?: string;
    /** Debounce window in ms for pushing unsaved draft changes (default `150`). */
    debounceMs?: number;
    /** Polling fallback interval in ms when Reverb is disconnected/disabled (default `1500`). */
    pollIntervalMs?: number;
    /** Optional fetch override for deterministic tests. */
    fetchImpl?: typeof fetch;
    /** Optional realtime status override for deterministic UI state tests. */
    realtimeStatusOverride?: RealtimeStatus;
    /** Optional callback fired whenever the computed preview URI updates. */
    onUriChange?: (uri: string | null) => void;
    /** Active Blueprint definition for Click-to-Edit pill labels, icons, and block resolution. */
    blueprintDef?: ResolvedBlueprintDef | null;
    /** Currently selected/linked Click-to-Edit target (field or block). */
    selectedTarget?: PreviewTarget | null;
    /** Whether the current selection originated from the preview or the editor. */
    selectionOrigin?: PreviewSelectionOrigin | null;
    /** Optional controlled Click-to-Edit state (defaults to `localStorage`-persisted ON). */
    clickToEditEnabled?: boolean;
    /** Fired when the user toggles Click-to-Edit via toolbar button or `Cmd+Shift+E`. */
    onClickToEditChange?: (enabled: boolean) => void;
    /** Fired when the user clicks an annotated element (or clears selection) in the preview. */
    onSelectTarget?: (target: PreviewTarget | null) => void;
    /** Fired when the user clicks through to an entry rendered from `collection()` / relations / `stoke_entry()`. */
    onSelectEntry?: (entry: PreviewReferencedEntry) => void;
    /** Fired when the user invokes a block quick action (`↑`, `↓`, `EyeOff`) on a selected block pill. */
    onBlockAction?: (resolved: ResolvedPreviewBlock, action: BlockQuickAction) => void;
    /** Fired when marker detection changes (`true` when `>= 1` marker exists, `false` otherwise). */
    onMarkersAvailableChange?: (hasMarkers: boolean) => void;
    /** Fired when `Esc` is pressed inside the preview iframe. */
    onRequestCloseOverlayUi?: () => void;
    /** Monotonic counter triggering an in-place re-render (e.g. after saving a slideout entry). */
    refreshTrigger?: number;
    /** Disables block quick actions when the editor is read-only or saving. */
    readOnly?: boolean;
    className?: string;
}

export function loadClickToEditPreference(): boolean {
    if (typeof window === 'undefined') return true;
    try {
        const stored = window.localStorage.getItem(CLICK_TO_EDIT_STORAGE_KEY);
        return stored === null ? true : stored === 'true';
    } catch {
        return true;
    }
}

const VIEWPORT_OPTIONS: ReadonlyArray<{
    id: PreviewViewport;
    label: string;
    icon: typeof Monitor;
}> = [
    { id: 'desktop', label: 'Desktop viewport', icon: Monitor },
    { id: 'tablet', label: 'Tablet viewport (768px)', icon: Tablet },
    { id: 'mobile', label: 'Mobile viewport (390px)', icon: Smartphone },
];

export function formatPreviewLatency(renderUs: number): string {
    if (!Number.isFinite(renderUs) || renderUs <= 0) {
        return '0.1ms';
    }
    if (renderUs < 1000) {
        return `${Math.round(renderUs)}µs`;
    }
    const ms = renderUs / 1000;
    return `${ms < 10 ? ms.toFixed(1) : Math.round(ms)}ms`;
}

function formatAgeSince(iso: string | null | undefined, nowMs: number): string {
    if (!iso) return 'moments ago';
    const parsed = Date.parse(iso);
    if (Number.isNaN(parsed)) return 'moments ago';
    const diffSec = Math.max(1, Math.round((nowMs - parsed) / 1000));
    if (diffSec < 60) return `${diffSec}s ago`;
    const mins = Math.round(diffSec / 60);
    if (mins < 60) return `${mins}m ago`;
    const hrs = Math.round(mins / 60);
    return `${hrs}h ago`;
}

function isDroppedRealtimeStatus(status: RealtimeStatus): boolean {
    return status === 'reconnecting' || status === 'disconnected' || status === 'failed';
}

function buildPreviewHeaders(): Record<string, string> {
    const socketId = getRealtimeSocketId();
    return buildJsonHeaders(socketId ? { 'X-Socket-ID': socketId } : {});
}

async function extractForbiddenMessage(res: Response): Promise<string | null> {
    const body = (await res.json().catch(() => null)) as {
        message?: unknown;
        error?: unknown;
    } | null;
    if (typeof body?.message === 'string' && body.message.trim().length > 0) {
        return body.message.trim();
    }
    if (
        typeof body?.error === 'string' &&
        body.error.trim().length > 0 &&
        body.error.trim().toLowerCase() !== 'forbidden'
    ) {
        return body.error.trim();
    }
    return null;
}

async function copyTextToClipboard(text: string): Promise<boolean> {
    if (typeof navigator !== 'undefined' && navigator.clipboard?.writeText) {
        try {
            await navigator.clipboard.writeText(text);
            return true;
        } catch {
            // Fall through to legacy execCommand fallback (e.g. non-HTTPS LAN origin).
        }
    }
    if (typeof document === 'undefined' || typeof document.execCommand !== 'function') {
        return false;
    }
    const textarea = document.createElement('textarea');
    textarea.value = text;
    textarea.setAttribute('readonly', '');
    textarea.style.position = 'fixed';
    textarea.style.top = '-9999px';
    textarea.style.opacity = '0';
    document.body.appendChild(textarea);
    try {
        textarea.focus();
        textarea.select();
        return document.execCommand('copy');
    } catch {
        return false;
    } finally {
        document.body.removeChild(textarea);
    }
}

/**
 * Real-time Split-Screen Live Preview Pane (`T5.2`, v0.2 Click-to-Edit Overlays).
 *
 * Implements Paraframe frames:
 * - `frame:x3jnuw562v` (healthy split preview, Desktop/Tablet/Mobile switcher, `Idiomorph` latency)
 * - `frame:7fnm3b0owy` (render error card above stale non-blurred last working preview)
 * - `frame:0pw8gcnwuv` (amber `Reconnecting…` indicator + slim 1.5s polling fallback banner)
 * - `frame:br0qt008pt` (Click-to-Edit toolbar toggle, hover & selected overlays + block actions)
 * - `frame:2w7gt43uej` (inspector field jump with smart pill placement below inline targets)
 * - `frame:kbaanixo7t` (quiet two-line grey notice strip when template has zero markers)
 */
export function LivePreviewPane({
    collection,
    entryId,
    site,
    blueprint,
    slug,
    status,
    publishedAt,
    originId,
    data,
    bodyMarkdown,
    isDirty,
    fallbackUri,
    cpPrefix = resolveCpPrefixFromDom(),
    debounceMs = 150,
    pollIntervalMs = 1500,
    fetchImpl,
    realtimeStatusOverride,
    onUriChange,
    blueprintDef = null,
    selectedTarget = null,
    selectionOrigin = null,
    clickToEditEnabled,
    onClickToEditChange,
    onSelectTarget,
    onSelectEntry,
    onBlockAction,
    onMarkersAvailableChange,
    onRequestCloseOverlayUi,
    refreshTrigger = 0,
    readOnly = false,
    className,
}: LivePreviewPaneProps) {
    const normalizedPrefix = cpPrefix.replace(/\/+$/, '');
    const doFetch = fetchImpl ?? globalThis.fetch;

    const liveRealtimeStatus = useRealtimeStatus();
    const realtimeEcho = useRealtimeEcho();
    const realtimeStatus = realtimeStatusOverride ?? liveRealtimeStatus;
    const isReconnecting = isDroppedRealtimeStatus(realtimeStatus);
    const shouldPoll =
        isReconnecting || (realtimeStatusOverride === undefined && shouldUsePollingFallback(realtimeStatus));

    const [viewport, setViewport] = React.useState<PreviewViewport>('desktop');
    const [uncontrolledClickToEdit, setUncontrolledClickToEdit] = React.useState<boolean>(() =>
        loadClickToEditPreference(),
    );
    const effectiveClickToEdit = clickToEditEnabled ?? uncontrolledClickToEdit;
    const [iframeLoadRevision, setIframeLoadRevision] = React.useState(0);
    const [morphRevision, setMorphRevision] = React.useState(0);
    const [markersCount, setMarkersCount] = React.useState<number | null>(null);
    const [noticeDismissed, setNoticeDismissed] = React.useState(false);

    const [sessionState, setSessionState] = React.useState<PreviewSessionState | null>(null);
    const [iframeSrc, setIframeSrc] = React.useState<string | null>(null);
    const [bootError, setBootError] = React.useState<string | null>(null);
    const [isPushing, setIsPushing] = React.useState(false);
    const [copiedDetails, setCopiedDetails] = React.useState(false);
    const [nowMs, setNowMs] = React.useState<number>(() => Date.now());
    const [sessionResetCounter, setSessionResetCounter] = React.useState(0);

    const toggleClickToEdit = React.useCallback(() => {
        const next = !effectiveClickToEdit;
        if (clickToEditEnabled === undefined) {
            setUncontrolledClickToEdit(next);
        }
        try {
            window.localStorage.setItem(CLICK_TO_EDIT_STORAGE_KEY, String(next));
        } catch {
            // Ignore storage errors.
        }
        if (!next) {
            onSelectTarget?.(null);
        }
        onClickToEditChange?.(next);
    }, [clickToEditEnabled, effectiveClickToEdit, onClickToEditChange, onSelectTarget]);

    // Non-conflicting keyboard shortcut `Cmd+Shift+E` / `Ctrl+Shift+E` toggles Click to edit.
    React.useEffect(() => {
        const onKeyDown = (event: KeyboardEvent) => {
            if (
                (event.metaKey || event.ctrlKey) &&
                event.shiftKey &&
                !event.altKey &&
                event.key.toLowerCase() === 'e'
            ) {
                event.preventDefault();
                toggleClickToEdit();
            }
        };
        window.addEventListener('keydown', onKeyDown);
        return () => window.removeEventListener('keydown', onKeyDown);
    }, [toggleClickToEdit]);

    const handleMarkersCountChange = React.useCallback(
        (count: number | null) => {
            setMarkersCount(count);
            if (count !== null && count > 0) {
                setNoticeDismissed(false);
            }
            onMarkersAvailableChange?.(count !== null && count > 0);
        },
        [onMarkersAvailableChange],
    );

    const handleCopyHelperSnippet = React.useCallback(async () => {
        const copied = await copyTextToClipboard(CLICK_TO_EDIT_HELPER_SNIPPET);
        if (copied) {
            toast(`Copied ${CLICK_TO_EDIT_HELPER_SNIPPET} helper.`);
        } else {
            toast.error('Could not copy template helper.');
        }
    }, []);

    const iframeRef = React.useRef<HTMLIFrameElement | null>(null);
    const pendingScrollRef = React.useRef<{ x: number; y: number } | null>(null);
    const lastAppliedVersionRef = React.useRef<number>(0);
    const lastKnownVersionRef = React.useRef<number>(0);
    const lastLoadedUrlRef = React.useRef<string | null>(null);
    const pushSeqRef = React.useRef<number>(0);
    const pushAbortRef = React.useRef<AbortController | null>(null);
    const htmlAbortRef = React.useRef<AbortController | null>(null);
    const metaAbortRef = React.useRef<AbortController | null>(null);
    const sessionTokenRef = React.useRef<string | null>(null);
    const sessionPreviewUrlRef = React.useRef<string | null>(null);
    const mountedRef = React.useRef(true);

    const latestDraftRef = React.useRef({
        collection,
        entryId: entryId ?? null,
        site,
        blueprint,
        slug,
        status,
        publishedAt,
        originId: originId ?? null,
        data,
        bodyMarkdown,
        isDirty,
    });
    latestDraftRef.current = {
        collection,
        entryId: entryId ?? null,
        site,
        blueprint,
        slug,
        status,
        publishedAt,
        originId: originId ?? null,
        data,
        bodyMarkdown,
        isDirty,
    };

    const draftSignature = React.useMemo(
        () =>
            JSON.stringify({
                blueprint,
                slug,
                status,
                publishedAt,
                originId: originId ?? null,
                data,
                bodyMarkdown,
                isDirty,
            }),
        [blueprint, bodyMarkdown, data, isDirty, originId, publishedAt, slug, status],
    );

    const lastPushedSignatureRef = React.useRef<string | null>(null);
    const latestDraftSignatureRef = React.useRef(draftSignature);
    latestDraftSignatureRef.current = draftSignature;

    React.useEffect(() => {
        mountedRef.current = true;
        return () => {
            mountedRef.current = false;
        };
    }, []);

    // Tick relative age label ("from 40s ago") while a render error is displayed.
    React.useEffect(() => {
        if (!sessionState?.renderError) {
            return undefined;
        }
        setNowMs(Date.now());
        const timer = window.setInterval(() => {
            setNowMs(Date.now());
        }, 5000);
        return () => window.clearInterval(timer);
    }, [sessionState?.renderError]);

    React.useEffect(() => {
        onUriChange?.(sessionState?.uri ?? fallbackUri ?? null);
    }, [fallbackUri, onUriChange, sessionState?.uri]);

    const applyHtmlVersion = React.useCallback(
        async (previewUrl: string, version: number, forceReload = false) => {
            if (!previewUrl || version <= 0) return;
            if (!forceReload && version <= lastAppliedVersionRef.current && lastLoadedUrlRef.current) {
                return;
            }

            const versionedUrl = `${previewUrl}?v=${version}`;
            const iframe = iframeRef.current;

            // Initial load (no iframe src yet) or explicit reload: let the browser load `src` directly.
            if (forceReload || !lastLoadedUrlRef.current || !iframe) {
                lastAppliedVersionRef.current = version;
                lastLoadedUrlRef.current = versionedUrl;
                setIframeSrc(versionedUrl);
                return;
            }

            htmlAbortRef.current?.abort();
            const controller = new AbortController();
            htmlAbortRef.current = controller;

            try {
                const res = await doFetch(versionedUrl, {
                    method: 'GET',
                    credentials: 'same-origin',
                    headers: {
                        Accept: 'text/html',
                        'X-Requested-With': 'XMLHttpRequest',
                    },
                    signal: controller.signal,
                });
                if (!res.ok) {
                    return;
                }
                const html = await res.text();
                if (!mountedRef.current || controller.signal.aborted) {
                    return;
                }
                if (version < lastAppliedVersionRef.current) {
                    return;
                }

                lastAppliedVersionRef.current = version;
                const currentIframe = iframeRef.current;
                if (!currentIframe) {
                    lastLoadedUrlRef.current = versionedUrl;
                    setIframeSrc(versionedUrl);
                    return;
                }

                const morphResult = morphPreviewIframe(
                    currentIframe,
                    html,
                    (scrollX, scrollY) => {
                        pendingScrollRef.current = { x: scrollX, y: scrollY };
                        lastLoadedUrlRef.current = versionedUrl;
                        setIframeSrc(versionedUrl);
                    },
                );
                if (morphResult.mode === 'morphed') {
                    setMorphRevision((rev) => rev + 1);
                }
            } catch (error) {
                if ((error as { name?: string })?.name === 'AbortError') {
                    return;
                }
                // Fallback to direct iframe reload if fetch fails transiently.
                lastAppliedVersionRef.current = version;
                lastLoadedUrlRef.current = versionedUrl;
                setIframeSrc(versionedUrl);
            }
        },
        [doFetch],
    );

    const pushDraftToSession = React.useCallback(
        async (options?: { retry?: boolean; forceHtml?: boolean }) => {
            const token = sessionTokenRef.current;
            if (!token) return;

            pushAbortRef.current?.abort();
            metaAbortRef.current?.abort();
            const controller = new AbortController();
            pushAbortRef.current = controller;
            const seq = ++pushSeqRef.current;
            const draft = latestDraftRef.current;
            lastPushedSignatureRef.current = latestDraftSignatureRef.current;

            setIsPushing(true);
            try {
                const res = await cpFetch(
                    `${normalizedPrefix}/preview/${encodeURIComponent(token)}`,
                    {
                        method: 'POST',
                        credentials: 'same-origin',
                        headers: buildPreviewHeaders(),
                        body: JSON.stringify({
                            collection: draft.collection,
                            entryId: draft.entryId,
                            site: draft.site,
                            blueprint: draft.blueprint,
                            slug: draft.slug,
                            status: draft.status,
                            publishedAt: draft.publishedAt,
                            originId: draft.originId,
                            data: draft.data,
                            bodyMarkdown: draft.bodyMarkdown,
                            isDirty: draft.isDirty,
                            retry: Boolean(options?.retry),
                        }),
                        signal: controller.signal,
                    },
                    {
                        fetchImpl,
                        cpPrefix: normalizedPrefix,
                        notifyOnFailure: false,
                    },
                );

                if (!res.ok) {
                    if (
                        mountedRef.current &&
                        !controller.signal.aborted &&
                        seq === pushSeqRef.current
                    ) {
                        if (isCsrfMismatchResponse(res) || res.status === 401) {
                            notifyCsrfMismatchToast({ refreshed: false });
                            setBootError(
                                res.status === 401
                                    ? 'Session expired. Reload to sign back in and resume live preview.'
                                    : 'Session security token expired. Reload to refresh your session and resume live preview.',
                            );
                        } else if (res.status === 403) {
                            sessionTokenRef.current = null;
                            const serverMessage = await extractForbiddenMessage(res);
                            if (
                                !mountedRef.current ||
                                controller.signal.aborted ||
                                seq !== pushSeqRef.current
                            ) {
                                return;
                            }
                            setBootError(
                                serverMessage ??
                                    'Preview session expired. Try again to start a new preview.',
                            );
                        }
                    }
                    return;
                }

                const next = (await res.json()) as PreviewSessionState;
                if (!mountedRef.current || controller.signal.aborted || seq !== pushSeqRef.current) {
                    return;
                }
                if (next.version < lastKnownVersionRef.current) {
                    return;
                }
                lastKnownVersionRef.current = next.version;

                setBootError(null);
                setSessionState(next);
                sessionPreviewUrlRef.current = next.previewUrl;

                if (options?.retry) {
                    setNoticeDismissed(false);
                }
                if (!next.hasRenderError && next.hasLastGoodHtml) {
                    void applyHtmlVersion(next.previewUrl, next.version, Boolean(options?.forceHtml));
                }
            } catch (error) {
                if ((error as { name?: string })?.name !== 'AbortError' && mountedRef.current) {
                    setBootError('Unable to reach the preview server.');
                }
            } finally {
                if (mountedRef.current && seq === pushSeqRef.current) {
                    setIsPushing(false);
                }
            }
        },
        [applyHtmlVersion, fetchImpl, normalizedPrefix],
    );

    // Mint a session- & user-bound Live Preview session when opening or switching entries.
    React.useEffect(() => {
        const controller = new AbortController();
        lastAppliedVersionRef.current = 0;
        lastKnownVersionRef.current = 0;
        lastLoadedUrlRef.current = null;
        sessionTokenRef.current = null;
        sessionPreviewUrlRef.current = null;
        setSessionState(null);
        setIframeSrc(null);
        setBootError(null);
        setMarkersCount(null);
        setNoticeDismissed(false);

        const initialDraft = latestDraftRef.current;
        const initialSignature = JSON.stringify({
            blueprint: initialDraft.blueprint,
            slug: initialDraft.slug,
            status: initialDraft.status,
            publishedAt: initialDraft.publishedAt,
            originId: initialDraft.originId,
            data: initialDraft.data,
            bodyMarkdown: initialDraft.bodyMarkdown,
            isDirty: initialDraft.isDirty,
        });

        void (async () => {
            try {
                const res = await cpFetch(
                    `${normalizedPrefix}/preview/session`,
                    {
                        method: 'POST',
                        credentials: 'same-origin',
                        headers: buildPreviewHeaders(),
                        body: JSON.stringify(initialDraft),
                        signal: controller.signal,
                    },
                    {
                        fetchImpl,
                        cpPrefix: normalizedPrefix,
                        notifyOnFailure: false,
                    },
                );
                if (!res.ok) {
                    if (mountedRef.current && !controller.signal.aborted) {
                        if (isCsrfMismatchResponse(res) || res.status === 401) {
                            notifyCsrfMismatchToast({ refreshed: false });
                            setBootError(
                                res.status === 401
                                    ? 'Session expired. Reload to sign back in and resume live preview.'
                                    : 'Session security token expired. Reload to refresh your session and start live preview.',
                            );
                        } else if (res.status === 403) {
                            const serverMessage = await extractForbiddenMessage(res);
                            if (!mountedRef.current || controller.signal.aborted) {
                                return;
                            }
                            setBootError(
                                serverMessage ?? `Could not start live preview (HTTP ${res.status}).`,
                            );
                        } else {
                            setBootError(`Could not start live preview (HTTP ${res.status}).`);
                        }
                    }
                    return;
                }
                const created = (await res.json()) as PreviewSessionState;
                if (!mountedRef.current || controller.signal.aborted) {
                    return;
                }
                sessionTokenRef.current = created.token;
                sessionPreviewUrlRef.current = created.previewUrl;
                lastKnownVersionRef.current = created.version;
                lastPushedSignatureRef.current = initialSignature;
                setSessionState(created);

                if (created.hasLastGoodHtml) {
                    const initialUrl = `${created.previewUrl}?v=${created.version}`;
                    lastAppliedVersionRef.current = created.version;
                    lastLoadedUrlRef.current = initialUrl;
                    setIframeSrc(initialUrl);
                }
            } catch (error) {
                if ((error as { name?: string })?.name !== 'AbortError' && mountedRef.current) {
                    setBootError('Could not connect to live preview.');
                }
            }
        })();

        return () => {
            controller.abort();
            pushAbortRef.current?.abort();
            htmlAbortRef.current?.abort();
            metaAbortRef.current?.abort();
            const tokenToRelease = sessionTokenRef.current;
            sessionTokenRef.current = null;
            if (tokenToRelease && typeof doFetch === 'function') {
                void doFetch(`${normalizedPrefix}/preview/${encodeURIComponent(tokenToRelease)}`, {
                    method: 'DELETE',
                    credentials: 'same-origin',
                    headers: {
                        'X-Requested-With': 'XMLHttpRequest',
                        ...buildCsrfHeaders(),
                    },
                    keepalive: true,
                }).catch(() => {});
            }
        };
    }, [collection, doFetch, entryId, fetchImpl, normalizedPrefix, sessionResetCounter, site]);

    // Debounced (150ms) transient draft pushes whenever form fields change.
    React.useEffect(() => {
        if (!sessionState?.token) return undefined;
        if (lastPushedSignatureRef.current === draftSignature) {
            return undefined;
        }
        const timer = window.setTimeout(() => {
            lastPushedSignatureRef.current = draftSignature;
            void pushDraftToSession();
        }, debounceMs);

        return () => window.clearTimeout(timer);
    }, [debounceMs, draftSignature, pushDraftToSession, sessionState?.token]);

    // Trigger an immediate in-place refresh when external state changes (e.g. saving a slideout entry).
    const lastRefreshTriggerRef = React.useRef(refreshTrigger);
    React.useEffect(() => {
        if (refreshTrigger === lastRefreshTriggerRef.current) return;
        lastRefreshTriggerRef.current = refreshTrigger;
        if (!sessionTokenRef.current) return;
        void pushDraftToSession({ retry: false });
    }, [pushDraftToSession, refreshTrigger]);

    // Subscribe to Reverb `private-cp.preview.{token}` for instant `.preview.updated` events.
    React.useEffect(() => {
        const token = sessionState?.token;
        const channelName = sessionState?.channel;
        if (!token || !channelName) return undefined;

        const echoInstance = realtimeEcho;
        if (!echoInstance) {
            return undefined;
        }

        const privateChannel = echoInstance.private(channelName);
        const handleUpdated = (payload: PreviewUpdatedEventPayload) => {
            if (!mountedRef.current || payload.token !== token) return;
            // Enforce strict monotonicity so out-of-order Reverb frames never regress state.
            if (payload.version < lastKnownVersionRef.current) {
                return;
            }
            const previewUrl = sessionPreviewUrlRef.current ?? `${normalizedPrefix}/preview/${token}`;

            if (payload.hasErrors) {
                // Fetch full JSON metadata so the render error card shows exact template/line/message.
                void doFetch(`${previewUrl}?format=json`, {
                    method: 'GET',
                    credentials: 'same-origin',
                    headers: { Accept: 'application/json', 'X-Requested-With': 'XMLHttpRequest' },
                })
                    .then((r) => (r.ok ? (r.json() as Promise<PreviewSessionState>) : null))
                    .then((meta) => {
                        if (
                            meta &&
                            mountedRef.current &&
                            meta.version >= lastKnownVersionRef.current
                        ) {
                            lastKnownVersionRef.current = meta.version;
                            setSessionState(meta);
                        }
                    })
                    .catch(() => {});
                return;
            }

            const isNewerVersion = payload.version > lastKnownVersionRef.current;
            lastKnownVersionRef.current = payload.version;
            setSessionState((prev) =>
                prev && payload.version >= prev.version
                    ? {
                          ...prev,
                          version: payload.version,
                          renderUs: payload.renderUs,
                          hasErrors: false,
                          hasRenderError: false,
                          renderError: null,
                          updatedAt: payload.updatedAt,
                          lastGoodAt: payload.updatedAt,
                          hasLastGoodHtml: true,
                      }
                    : prev,
            );
            void applyHtmlVersion(previewUrl, payload.version);

            // When a newer version arrives via Reverb (e.g. from another tab or external update),
            // sync JSON metadata so `referencedEntries` stays aligned with the morphed HTML.
            if (isNewerVersion) {
                metaAbortRef.current?.abort();
                const metaController = new AbortController();
                metaAbortRef.current = metaController;
                void doFetch(`${previewUrl}?format=json`, {
                    method: 'GET',
                    credentials: 'same-origin',
                    headers: { Accept: 'application/json', 'X-Requested-With': 'XMLHttpRequest' },
                    signal: metaController.signal,
                })
                    .then((r) => (r.ok ? (r.json() as Promise<PreviewSessionState>) : null))
                    .then((meta) => {
                        if (
                            meta &&
                            mountedRef.current &&
                            !metaController.signal.aborted &&
                            meta.version >= lastKnownVersionRef.current
                        ) {
                            lastKnownVersionRef.current = meta.version;
                            setSessionState(meta);
                        }
                    })
                    .catch(() => {});
            }
        };

        privateChannel.listen(STOKE_EVENTS.PREVIEW_UPDATED, handleUpdated);
        return () => {
            try {
                privateChannel.stopListening(STOKE_EVENTS.PREVIEW_UPDATED, handleUpdated);
                echoInstance.leave(channelName);
            } catch {
                // Ignore teardown errors.
            }
        };
    }, [
        applyHtmlVersion,
        doFetch,
        normalizedPrefix,
        realtimeEcho,
        sessionState?.channel,
        sessionState?.token,
    ]);

    // Bounded 1,500ms HTTP polling fallback whenever Reverb is disconnected/reconnecting/disabled.
    React.useEffect(() => {
        const token = sessionState?.token;
        const previewUrl = sessionState?.previewUrl;
        if (!token || !previewUrl || !shouldPoll || pollIntervalMs <= 0) {
            return undefined;
        }

        let activePollController: AbortController | null = null;
        const pollSnapshot = async () => {
            activePollController?.abort();
            const controller = new AbortController();
            activePollController = controller;
            try {
                const res = await doFetch(`${previewUrl}?format=json`, {
                    method: 'GET',
                    credentials: 'same-origin',
                    headers: { Accept: 'application/json', 'X-Requested-With': 'XMLHttpRequest' },
                    signal: controller.signal,
                });
                if (!res.ok) return;
                const latest = (await res.json()) as PreviewSessionState;
                if (!mountedRef.current || controller.signal.aborted) return;
                if (latest.version < lastKnownVersionRef.current) return;
                lastKnownVersionRef.current = latest.version;
                setSessionState(latest);
                if (
                    !latest.hasRenderError &&
                    latest.hasLastGoodHtml &&
                    latest.version > lastAppliedVersionRef.current
                ) {
                    void applyHtmlVersion(latest.previewUrl, latest.version);
                }
            } catch {
                // Ignore transient poll/abort errors; next tick retries.
            }
        };

        const timer = window.setInterval(() => {
            void pollSnapshot();
        }, pollIntervalMs);

        return () => {
            window.clearInterval(timer);
            activePollController?.abort();
        };
    }, [applyHtmlVersion, doFetch, pollIntervalMs, sessionState?.previewUrl, sessionState?.token, shouldPoll]);

    const handleIframeLoad = React.useCallback(() => {
        const pending = pendingScrollRef.current;
        const win = iframeRef.current?.contentWindow;
        if (pending && win && typeof win.scrollTo === 'function') {
            pendingScrollRef.current = null;
            try {
                win.scrollTo({ left: pending.x, top: pending.y, behavior: 'instant' });
            } catch {
                try {
                    win.scrollTo(pending.x, pending.y);
                } catch {
                    // Ignore scroll errors in JSDOM.
                }
            }
        }
        setNoticeDismissed(false);
        setIframeLoadRevision((rev) => rev + 1);
    }, []);

    const handleReconnectNow = React.useCallback(() => {
        const echoInstance = getRealtimeEcho();
        if (echoInstance) {
            try {
                const connector = echoInstance.connector as {
                    pusher?: { connect?: () => void };
                };
                connector.pusher?.connect?.();
            } catch {
                // Ignore reconnect trigger errors.
            }
        }
        void pushDraftToSession({ retry: false });
    }, [pushDraftToSession]);

    const handleCopyErrorDetails = React.useCallback(async () => {
        const err = sessionState?.renderError;
        if (!err) return;
        const location = err.template
            ? err.line
                ? `${err.template}:${err.line}`
                : err.template
            : 'template';
        const text = `${location}\n${err.message}`;
        const copied = await copyTextToClipboard(text);
        if (copied) {
            setCopiedDetails(true);
            toast('Copied render error details.');
            window.setTimeout(() => setCopiedDetails(false), 1800);
        } else {
            toast.error('Could not copy error details.');
        }
    }, [sessionState?.renderError]);

    const handleOpenInNewTab = React.useCallback(() => {
        const target = sessionState?.previewUrl;
        if (!target) {
            toast('Preview session is still initializing.');
            return;
        }
        window.open(target, '_blank', 'noopener,noreferrer');
    }, [sessionState?.previewUrl]);

    const displayUri = sessionState?.uri || fallbackUri || `/${slug || 'preview'}`;
    const renderError = sessionState?.renderError ?? null;
    const hasStaleWorkingPreview = Boolean(renderError && sessionState?.hasLastGoodHtml);
    const errorLocation = renderError?.template
        ? renderError.line
            ? `${renderError.template}:${renderError.line}`
            : renderError.template
        : null;

    return (
        <section
            aria-label="Live Preview"
            data-live-preview-pane=""
            className={cn('flex h-full min-h-0 flex-1 flex-col overflow-hidden bg-subtle', className)}
        >
            {/* Compact 40px Single-Line Preview Toolbar (`frame:x3jnuw562v`, `7fnm3b0owy`, `0pw8gcnwuv`, `br0qt008pt`) */}
            <div className="flex h-10 shrink-0 items-center gap-2 whitespace-nowrap border-b border-border bg-surface pl-3 pr-1.5">
                {/* Segmented Desktop / Tablet / Mobile Viewport Switcher */}
                <div
                    role="group"
                    aria-label="Preview viewport width"
                    className="inline-flex shrink-0 items-center rounded-sm border border-border bg-subtle p-0.5"
                >
                    {VIEWPORT_OPTIONS.map(({ id, label, icon: Icon }) => {
                        const active = viewport === id;
                        return (
                            <Tooltip key={id}>
                                <TooltipTrigger asChild>
                                    <button
                                        type="button"
                                        aria-label={label}
                                        aria-pressed={active}
                                        onClick={() => setViewport(id)}
                                        className={cn(
                                            'inline-flex h-6 w-[26px] items-center justify-center rounded-[4px] transition-colors cursor-pointer',
                                            active
                                                ? 'bg-surface text-ink shadow-sm'
                                                : 'text-ink-muted hover:text-ink',
                                        )}
                                    >
                                        <Icon
                                            className="h-3.5 w-3.5"
                                            strokeWidth={1.5}
                                            aria-hidden="true"
                                        />
                                    </button>
                                </TooltipTrigger>
                                <TooltipContent>{label}</TooltipContent>
                            </Tooltip>
                        );
                    })}
                </div>

                {/* Click-to-Edit Visual Overlay Toggle (`frame:br0qt008pt`) */}
                <Tooltip>
                    <TooltipTrigger asChild>
                        <button
                            type="button"
                            data-testid="preview-click-to-edit-toggle"
                            aria-pressed={effectiveClickToEdit}
                            onClick={toggleClickToEdit}
                            className={cn(
                                'inline-flex h-7 shrink-0 items-center gap-1.5 whitespace-nowrap rounded-sm border pl-[7px] pr-2 text-xs font-medium leading-4 transition-colors cursor-pointer',
                                effectiveClickToEdit
                                    ? 'border-signal/25 bg-accent-soft text-ink'
                                    : 'border-border bg-surface text-ink-secondary hover:bg-subtle hover:text-ink',
                            )}
                        >
                            <MousePointerClick
                                className={cn(
                                    'h-3.5 w-3.5 shrink-0',
                                    effectiveClickToEdit ? 'text-signal-strong' : 'text-ink-muted',
                                )}
                                strokeWidth={1.5}
                                aria-hidden="true"
                            />
                            <span>Click to edit</span>
                        </button>
                    </TooltipTrigger>
                    <TooltipContent>
                        {effectiveClickToEdit
                            ? 'Click to edit is on (⌘⇧E)'
                            : 'Enable click to edit overlays (⌘⇧E)'}
                    </TooltipContent>
                </Tooltip>

                {/* Monospace URL Bar + Unsaved Draft Overlay Pill (only URL truncates with ellipsis) */}
                <div className="flex h-7 min-w-0 flex-1 items-center justify-between gap-2 rounded-sm border border-border bg-canvas pl-2 pr-1">
                    <span
                        title={displayUri}
                        className="min-w-0 flex-1 truncate font-mono text-[11px] text-ink-secondary"
                    >
                        {displayUri}
                    </span>
                    {(isDirty || sessionState?.isUnsavedOverlay) && (
                        <span className="shrink-0 whitespace-nowrap rounded-[4px] border border-border bg-surface px-1.5 py-0.5 text-[11px] font-medium leading-none text-draft">
                            Unsaved Draft Overlay
                        </span>
                    )}
                </div>

                {/* Right Status Indicator + Refresh + Open in New Tab */}
                <div className="flex shrink-0 items-center gap-2">
                    {renderError ? (
                        <span
                            data-preview-status="error"
                            className="inline-flex items-center gap-1.5 whitespace-nowrap text-xs font-medium text-danger"
                        >
                            <AlertCircle
                                className="h-3.5 w-3.5 shrink-0"
                                strokeWidth={1.5}
                                aria-hidden="true"
                            />
                            <span>Render failed</span>
                        </span>
                    ) : isReconnecting ? (
                        <span
                            data-preview-status="reconnecting"
                            className="inline-flex items-center gap-1.5 whitespace-nowrap text-xs font-medium text-draft"
                        >
                            <Unplug
                                className="h-3.5 w-3.5 shrink-0"
                                strokeWidth={1.5}
                                aria-hidden="true"
                            />
                            <span>Reconnecting…</span>
                        </span>
                    ) : (
                        <span
                            data-preview-status="live"
                            className="inline-flex items-center gap-1.5 whitespace-nowrap font-mono text-[11px] text-ink-muted tabular-nums"
                        >
                            <span
                                className={cn(
                                    'h-1.5 w-1.5 shrink-0 rounded-full',
                                    isPushing ? 'bg-draft' : 'bg-published',
                                )}
                                aria-hidden="true"
                            />
                            <span>
                                Idiomorph ·{' '}
                                {sessionState
                                    ? formatPreviewLatency(sessionState.renderUs)
                                    : '…'}
                            </span>
                        </span>
                    )}

                    <Tooltip>
                        <TooltipTrigger asChild>
                            <button
                                type="button"
                                aria-label="Refresh preview"
                                disabled={(!sessionState?.token && !bootError) || isPushing}
                                onClick={() => {
                                    if (!sessionTokenRef.current) {
                                        setSessionResetCounter((c) => c + 1);
                                    } else {
                                        void pushDraftToSession({ retry: true, forceHtml: false });
                                    }
                                }}
                                className="inline-flex h-7 w-7 items-center justify-center rounded-sm text-ink-muted transition-colors hover:bg-subtle hover:text-ink disabled:opacity-50 cursor-pointer"
                            >
                                <RotateCw
                                    className={cn('h-3.5 w-3.5', isPushing && 'animate-spin')}
                                    strokeWidth={1.5}
                                    aria-hidden="true"
                                />
                            </button>
                        </TooltipTrigger>
                        <TooltipContent>Refresh preview</TooltipContent>
                    </Tooltip>

                    <Tooltip>
                        <TooltipTrigger asChild>
                            <button
                                type="button"
                                aria-label="Open preview in new tab"
                                disabled={!sessionState?.previewUrl}
                                onClick={handleOpenInNewTab}
                                className="inline-flex h-7 w-7 items-center justify-center rounded-sm text-ink-muted transition-colors hover:bg-subtle hover:text-ink disabled:opacity-50 cursor-pointer"
                            >
                                <ExternalLink
                                    className="h-3.5 w-3.5"
                                    strokeWidth={1.5}
                                    aria-hidden="true"
                                />
                            </button>
                        </TooltipTrigger>
                        <TooltipContent>Open in new tab</TooltipContent>
                    </Tooltip>
                </div>
            </div>

            {/* Slim Amber Reconnecting Notice Strip (`frame:0pw8gcnwuv`) */}
            {isReconnecting && (
                <div
                    role="status"
                    data-preview-reconnecting-banner=""
                    className="flex shrink-0 items-center justify-between gap-3 border-b border-warning-border bg-warning-soft px-3 py-1.5 text-xs"
                >
                    <p className="min-w-0 truncate text-ink-secondary">
                        <strong className="font-semibold text-draft">
                            Live connection lost.
                        </strong>{' '}
                        The preview now refreshes every 1.5s while we reconnect.
                    </p>
                    <button
                        type="button"
                        onClick={handleReconnectNow}
                        className="shrink-0 rounded-sm border border-border-strong bg-surface px-2.5 py-1 text-xs font-medium text-ink transition-colors hover:bg-subtle cursor-pointer"
                    >
                        Reconnect now
                    </button>
                </div>
            )}

            {/* Quiet Two-Line Neutral Grey Notice Strip when Template Has Zero Click-to-Edit Markers (`frame:kbaanixo7t`) */}
            {effectiveClickToEdit &&
                !isReconnecting &&
                !renderError &&
                !bootError &&
                markersCount === 0 &&
                !noticeDismissed && (
                    <div
                        role="status"
                        data-testid="preview-no-markers-notice"
                        className="flex shrink-0 items-center gap-2 border-b border-border bg-subtle py-1.5 pl-3 pr-1.5 text-xs leading-[18px] text-ink-secondary"
                    >
                        <Info
                            className="mt-0.5 h-3.5 w-3.5 shrink-0 self-start text-ink-secondary"
                            strokeWidth={1.5}
                            aria-hidden="true"
                        />
                        <p className="min-w-0 flex-1">
                            <span className="block">
                                No click-to-edit markers in this template yet.
                            </span>
                            <span className="mt-0.5 block">
                                Add{' '}
                                <code className="inline-block whitespace-nowrap rounded-[4px] border border-border bg-surface px-1 font-mono text-[11px] leading-4 text-ink">
                                    {CLICK_TO_EDIT_HELPER_SNIPPET}
                                </code>{' '}
                                inside an element&apos;s tag, like &lt;h1 …&gt;.
                            </span>
                        </p>
                        <button
                            type="button"
                            onClick={() => void handleCopyHelperSnippet()}
                            className="h-6 shrink-0 rounded-sm border border-border-strong bg-surface px-2 text-xs font-medium leading-4 text-ink transition-colors hover:bg-interactive-hover cursor-pointer"
                        >
                            Copy helper
                        </button>
                        <button
                            type="button"
                            title="Dismiss"
                            aria-label="Dismiss"
                            onClick={() => setNoticeDismissed(true)}
                            className="-ml-1 inline-flex h-7 w-7 shrink-0 items-center justify-center rounded-sm text-ink-muted transition-colors hover:bg-surface hover:text-ink cursor-pointer"
                        >
                            <X className="h-3.5 w-3.5" strokeWidth={1.5} aria-hidden="true" />
                        </button>
                    </div>
                )}

            {/* Main Preview Stage */}
            <div className="flex min-h-0 flex-1 flex-col overflow-auto p-4">
                {/* Calm Render Error Card above the faded stale preview (`frame:7fnm3b0owy`) */}
                {renderError && (
                    <div
                        role="alert"
                        data-preview-error-card=""
                        className="mb-4 shrink-0 rounded-md border border-danger-border bg-surface p-4 shadow-sm"
                    >
                        <div className="flex items-start gap-2.5">
                            <AlertCircle
                                className="mt-0.5 h-4 w-4 shrink-0 text-danger"
                                strokeWidth={1.5}
                                aria-hidden="true"
                            />
                            <div className="min-w-0 flex-1">
                                <h3 className="text-[13.5px] font-semibold leading-snug text-ink">
                                    This page couldn&apos;t be rendered
                                </h3>
                                <p className="mt-0.5 text-xs text-ink-secondary">
                                    {hasStaleWorkingPreview
                                        ? `Showing the last working preview, from ${formatAgeSince(sessionState?.lastGoodAt, nowMs)}. Your edits are safe.`
                                        : 'Fix the template error below to render this preview. Your edits are safe.'}
                                </p>
                            </div>
                        </div>

                        <div className="mt-3 flex flex-wrap items-center gap-2.5">
                            <pre className="min-w-0 flex-1 overflow-x-auto rounded-sm border border-border bg-subtle px-3 py-2 font-mono text-xs leading-relaxed text-ink">
                                {errorLocation ? `${errorLocation}\n` : ''}
                                {renderError.message}
                            </pre>

                            <div className="flex shrink-0 items-center gap-2">
                                <button
                                    type="button"
                                    onClick={() => void handleCopyErrorDetails()}
                                    className="inline-flex h-8 items-center gap-1.5 rounded-md px-2.5 text-xs font-medium text-ink-secondary transition-colors hover:bg-subtle hover:text-ink cursor-pointer"
                                >
                                    {copiedDetails ? (
                                        <Check
                                            className="h-3.5 w-3.5 text-published"
                                            strokeWidth={1.5}
                                            aria-hidden="true"
                                        />
                                    ) : (
                                        <Copy
                                            className="h-3.5 w-3.5"
                                            strokeWidth={1.5}
                                            aria-hidden="true"
                                        />
                                    )}
                                    <span>Copy details</span>
                                </button>

                                <Button
                                    type="button"
                                    variant="secondary"
                                    size="sm"
                                    disabled={isPushing}
                                    onClick={() => void pushDraftToSession({ retry: true })}
                                    className="h-8 gap-1.5 text-xs"
                                >
                                    <RotateCw
                                        className={cn('h-3.5 w-3.5', isPushing && 'animate-spin')}
                                        strokeWidth={1.5}
                                        aria-hidden="true"
                                    />
                                    <span>Try again</span>
                                </Button>
                            </div>
                        </div>
                    </div>
                )}

                {bootError && !renderError && (
                    <div
                        role="alert"
                        className="mb-4 flex shrink-0 items-center justify-between gap-3 rounded-md border border-danger-border bg-surface px-4 py-3 text-xs text-ink-secondary shadow-sm"
                    >
                        <div className="flex items-center gap-2">
                            <AlertCircle
                                className="h-4 w-4 shrink-0 text-danger"
                                strokeWidth={1.5}
                                aria-hidden="true"
                            />
                            <span>{bootError}</span>
                        </div>
                        <Button
                            type="button"
                            variant="secondary"
                            size="sm"
                            onClick={() => {
                                if (!sessionTokenRef.current) {
                                    setSessionResetCounter((c) => c + 1);
                                } else {
                                    void pushDraftToSession({ retry: true, forceHtml: true });
                                }
                            }}
                        >
                            Try again
                        </Button>
                    </div>
                )}

                {/* Viewport-Constrained Same-Origin Preview Iframe + Parent-Hosted Click-to-Edit Overlay */}
                <div className="flex min-h-0 flex-1 justify-center">
                    <div
                        data-preview-viewport={viewport}
                        data-preview-stale={hasStaleWorkingPreview ? 'true' : 'false'}
                        className={cn(
                            'relative flex h-full min-h-[420px] flex-col overflow-hidden rounded-md border border-border bg-surface shadow-sm transition-[width,opacity] duration-150',
                            viewport === 'desktop' && 'w-full',
                            viewport === 'tablet' && 'w-[768px] max-w-full',
                            viewport === 'mobile' && 'w-[390px] max-w-full',
                            hasStaleWorkingPreview && 'opacity-50',
                        )}
                    >
                        {iframeSrc ? (
                            <>
                                <iframe
                                    ref={iframeRef}
                                    title="Live preview"
                                    src={iframeSrc}
                                    onLoad={handleIframeLoad}
                                    className="h-full w-full flex-1 border-0 bg-surface"
                                />
                                <PreviewClickToEditOverlay
                                    iframeRef={iframeRef}
                                    enabled={effectiveClickToEdit && !renderError}
                                    iframeLoadRevision={iframeLoadRevision}
                                    morphRevision={morphRevision}
                                    blueprint={blueprintDef}
                                    data={data}
                                    referencedEntries={sessionState?.referencedEntries ?? []}
                                    selectedTarget={selectedTarget}
                                    selectionOrigin={selectionOrigin}
                                    readOnly={readOnly}
                                    onSelectTarget={onSelectTarget}
                                    onSelectEntry={onSelectEntry}
                                    onBlockAction={onBlockAction}
                                    onMarkersCountChange={handleMarkersCountChange}
                                    onRequestCloseOverlayUi={onRequestCloseOverlayUi}
                                    onToggleClickToEdit={toggleClickToEdit}
                                />
                            </>
                        ) : (
                            <div className="flex flex-1 items-center justify-center p-8 text-xs text-ink-muted">
                                {bootError
                                    ? 'Preview unavailable.'
                                    : renderError
                                      ? 'No working preview snapshot yet.'
                                      : 'Rendering live preview…'}
                            </div>
                        )}
                    </div>
                </div>
            </div>
        </section>
    );
}
