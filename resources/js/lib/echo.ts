/**
 * Stoke Control Panel Laravel Reverb & Echo Client (`T5.1`).
 *
 * Configures `laravel-echo` + lazily loaded `pusher-js` exclusively from the public
 * `props.reverb` shared Inertia prop (which NEVER carries `REVERB_APP_SECRET`
 * or `REVERB_APP_ID`), and degrades cleanly to HTTP polling whenever Reverb is
 * disabled (`BROADCAST_CONNECTION=discard|log`), unauthenticated, or unreachable.
 *
 * Key invariants verified in `docs/research/R5.1_realtime_workflows_git_spike.md`:
 * - Never falls back to `laravel-echo`'s `NullConnector` (whose `"fake-socket-id"`
 *   causes `laravel-rust`'s `to_others()` to fail with HTTP 400 and falsely reports
 *   `"connected"`).
 * - Uses `pusher-js` v8 `channelAuthorization.customHandler` with live CSRF headers
 *   (`X-XSRF-TOKEN` preferred over `<meta name="csrf-token">`) and `credentials: 'same-origin'`
 *   so `/broadcasting/auth` succeeds across SPA login/session rotations without CSRF `403` mismatches.
 * - Uses `namespace: false`; dotted event names must be prefixed with `.` (see `STOKE_EVENTS`).
 */

import { useEffect, useRef, useSyncExternalStore } from 'react';
import type { LiveChannel, LiveEventHandler, LiveOptions, LiveTransport } from '@inertiajs/core';
import { createEchoTransport, type EchoInstance } from '@inertiajs/core/echo';
import Echo, { type ConnectionStatus } from 'laravel-echo';
import type Pusher from 'pusher-js';
import { buildJsonHeaders, cpFetch } from '@/lib/csrf';
import type { SharedReverbConfig } from '@/types/inertia';

/** Canonical Stoke real-time connection status (`'disabled'` when Reverb is off). */
export type RealtimeStatus = 'disabled' | ConnectionStatus;

/** Sanitized co-editor presence member payload returned by `presence-cp.entry.{collection}.{id}`. */
export interface PresenceMember {
    id: number;
    name: string;
    email: string;
    initials: string;
}

/**
 * Canonical Echo event names for Stoke's immediate Reverb broadcasts (`T5.1`).
 *
 * Because `laravel-echo`'s `EventFormatter` converts dots to backslashes even when
 * `namespace: false`, every dotted event name carries a leading `.` so Echo subscribes
 * verbatim.
 */
export const STOKE_EVENTS = {
    PREVIEW_UPDATED: '.preview.updated',
    ENTRY_SAVED: '.entry.saved',
    MCP_ACTION_LOGGED: '.mcp.action.logged',
    EDITORIAL_REVIEW_UPDATED: '.editorial.review.updated',
} as const;

/** Structural Pusher v8 channel authorization types (avoiding deep internal package paths). */
export interface BroadcastAuthParams {
    socketId: string;
    channelName: string;
}

export interface BroadcastAuthPayload {
    auth: string;
    channel_data?: string;
    shared_secret?: string;
}

export type BroadcastAuthCallback = (
    error: Error | null,
    authData: BroadcastAuthPayload | null,
) => void;

export type BroadcastAuthHandler = (
    params: BroadcastAuthParams,
    callback: BroadcastAuthCallback,
) => void;

/** Dependency overrides for deterministic unit tests (unused in production). */
export interface RealtimeDependencies {
    PusherCtor?: typeof Pusher;
    loadPusher?: () => Promise<typeof Pusher>;
    fetchImpl?: typeof fetch;
}

/** Valid Pusher/Reverb socket ID format (`^\d+\.\d+$`, matching `laravel-rust` `validate_socket`). */
const VALID_SOCKET_ID_RE = /^\d+\.\d+$/;
const DEFAULT_AUTH_ENDPOINT = '/broadcasting/auth';

type StatusListener = (status: RealtimeStatus) => void;

interface PendingLiveSubscription {
    transport: LiveTransport;
    channel: LiveChannel;
    event: string;
    handler: LiveEventHandler;
    attach: (unsubscribe: () => void) => void;
}

let realtimeEnabled = false;
let realtimeStatus: RealtimeStatus = 'disabled';
let activeConfigSignature: string | null = null;
let pendingConfigSignature: string | null = null;
let pendingLoadSeq = 0;
let cachedPusherCtor: typeof Pusher | null = null;
let activeInstance: Echo<'reverb'> | null = null;
let stopConnectionWatch: (() => void) | null = null;

const statusListeners = new Set<StatusListener>();
const instanceListeners = new Set<() => void>();
const pendingLiveSubscriptions = new Set<PendingLiveSubscription>();

function notifyInstanceListeners(): void {
    for (const listener of instanceListeners) {
        try {
            listener();
        } catch (error) {
            console.error('[Stoke Realtime] Instance listener error:', error);
        }
    }
}

function emitStatus(next: RealtimeStatus): void {
    if (realtimeStatus === next) {
        return;
    }
    realtimeStatus = next;
    for (const listener of statusListeners) {
        try {
            listener(next);
        } catch (error) {
            console.error('[Stoke Realtime] Status listener error:', error);
        }
    }
}

/** Sanitizes `authEndpoint` so credentials/CSRF headers are strictly restricted to same-origin paths. */
export function resolveSafeAuthEndpoint(raw?: string | null): string {
    const trimmed = raw?.trim() ?? '';
    if (
        trimmed.startsWith('/') &&
        !trimmed.startsWith('//') &&
        !trimmed.includes('\\') &&
        !trimmed.includes('://') &&
        !/[\u0000-\u001f\u007f]/.test(trimmed)
    ) {
        if (
            typeof window === 'undefined' ||
            !window.location?.origin ||
            window.location.origin === 'null'
        ) {
            return trimmed;
        }
        try {
            if (new URL(trimmed, window.location.origin).origin === window.location.origin) {
                return trimmed;
            }
        } catch {
            return DEFAULT_AUTH_ENDPOINT;
        }
    }
    return DEFAULT_AUTH_ENDPOINT;
}

/** Type guard verifying that a shared `reverb` config contains all required public fields. */
export function isReverbConfigEnabled(
    config?: SharedReverbConfig | null,
): config is SharedReverbConfig & { key: string; wsHost: string } {
    if (!config || !config.enabled) {
        return false;
    }
    return Boolean(config.key?.trim() && config.wsHost?.trim());
}

function configSignature(config: SharedReverbConfig & { key: string; wsHost: string }): string {
    return JSON.stringify([
        config.key.trim(),
        config.wsHost.trim(),
        config.wsPort ?? null,
        config.wssPort ?? null,
        config.wsPath.trim(),
        config.forceTls,
        resolveSafeAuthEndpoint(config.authEndpoint),
    ]);
}

/**
 * Builds a `pusher-js` v8 `channelAuthorization.customHandler` that posts JSON
 * `{ socket_id, channel_name }` to `/broadcasting/auth` with same-origin cookies
 * and live CSRF headers (`X-XSRF-TOKEN` preferred over `<meta name="csrf-token">`).
 */
export function createBroadcastAuthHandler(
    authEndpoint: string = DEFAULT_AUTH_ENDPOINT,
    fetchImpl?: typeof fetch,
): BroadcastAuthHandler {
    const endpoint = resolveSafeAuthEndpoint(authEndpoint);

    return ({ socketId, channelName }, callback) => {
        const doFetch = fetchImpl ?? globalThis.fetch;
        if (typeof doFetch !== 'function') {
            callback(new Error('Fetch API is unavailable for Reverb channel authorization.'), null);
            return;
        }

        if (!VALID_SOCKET_ID_RE.test(socketId)) {
            callback(new Error(`Invalid Reverb socket ID "${socketId}".`), null);
            return;
        }

        void cpFetch(
            endpoint,
            {
                method: 'POST',
                credentials: 'same-origin',
                headers: buildJsonHeaders(),
                body: JSON.stringify({
                    socket_id: socketId,
                    channel_name: channelName,
                }),
            },
            {
                fetchImpl,
                notifyOnFailure: false,
            },
        )
            .then(async (response) => {
                if (!response.ok) {
                    throw new Error(
                        `Broadcast channel authorization failed with HTTP ${response.status}.`,
                    );
                }
                const payload = (await response.json()) as Partial<BroadcastAuthPayload> | null;
                if (!payload || typeof payload.auth !== 'string' || payload.auth.length === 0) {
                    throw new Error('Broadcast channel authorization returned an invalid payload.');
                }
                callback(null, {
                    auth: payload.auth,
                    ...(typeof payload.channel_data === 'string'
                        ? { channel_data: payload.channel_data }
                        : {}),
                    ...(typeof payload.shared_secret === 'string'
                        ? { shared_secret: payload.shared_secret }
                        : {}),
                });
            })
            .catch((error: unknown) => {
                const err =
                    error instanceof Error
                        ? error
                        : new Error(String(error ?? 'Broadcast authorization error'));
                callback(err, null);
            });
    };
}

/**
 * Cleanly disconnects any active Reverb WebSocket, leaves all channels, and transitions
 * the client into `'disabled'` (HTTP polling fallback) mode.
 */
export function disconnectRealtime(): void {
    pendingLoadSeq += 1;
    pendingConfigSignature = null;
    pendingLiveSubscriptions.clear();
    stopConnectionWatch?.();
    stopConnectionWatch = null;

    const hadInstance = activeInstance !== null;
    if (activeInstance) {
        try {
            activeInstance.leaveAllChannels();
        } catch {
            // Ignore cleanup errors during teardown.
        }
        try {
            activeInstance.disconnect();
        } catch {
            // Ignore cleanup errors during teardown.
        }
        activeInstance = null;
    }

    realtimeEnabled = false;
    activeConfigSignature = null;
    if (hadInstance) {
        notifyInstanceListeners();
    }
    emitStatus('disabled');
}

function flushPendingLiveSubscriptions(): void {
    if (!isRealtimeEnabled() || pendingLiveSubscriptions.size === 0) {
        return;
    }
    const queued = Array.from(pendingLiveSubscriptions);
    pendingLiveSubscriptions.clear();
    for (const item of queued) {
        try {
            const unsub = item.transport.subscribe(item.channel, item.event, item.handler);
            item.attach(unsub);
        } catch (error) {
            console.warn(
                `[Stoke Realtime] Live prop subscription skipped for "${item.channel.name}":`,
                error,
            );
        }
    }
}

function initializeEchoWithPusher(
    config: SharedReverbConfig & { key: string; wsHost: string },
    nextSig: string,
    pusherCtor: typeof Pusher,
    fetchImpl?: typeof fetch,
): boolean {
    const authEndpoint = resolveSafeAuthEndpoint(config.authEndpoint);
    const trimmedPath = config.wsPath.trim();
    const defaultPort = config.forceTls ? 443 : 8080;

    try {
        const instance = new Echo<'reverb'>({
            broadcaster: 'reverb',
            key: config.key.trim(),
            wsHost: config.wsHost.trim(),
            wsPort: config.wsPort ?? defaultPort,
            wssPort: config.wssPort ?? config.wsPort ?? defaultPort,
            ...(trimmedPath.length > 0 ? { wsPath: trimmedPath } : {}),
            forceTLS: config.forceTls,
            enabledTransports: ['ws', 'wss'],
            namespace: false,
            withoutInterceptors: true,
            Pusher: pusherCtor,
            authEndpoint,
            channelAuthorization: {
                customHandler: createBroadcastAuthHandler(authEndpoint, fetchImpl),
            },
        });
        activeInstance = instance;
        activeConfigSignature = nextSig;
        pendingConfigSignature = null;
        realtimeEnabled = true;

        notifyInstanceListeners();
        emitStatus(instance.connectionStatus());
        stopConnectionWatch = instance.connector.onConnectionChange((nextStatus) => {
            if (realtimeEnabled) {
                emitStatus(nextStatus);
            }
        });
        flushPendingLiveSubscriptions();

        return true;
    } catch (error) {
        console.warn('[Stoke Realtime] Failed to initialize Reverb client; falling back to polling:', error);
        disconnectRealtime();
        return false;
    }
}

/**
 * Configures or updates the Control Panel's Laravel Reverb Echo connection from the
 * shared Inertia `reverb` prop.
 *
 * - Idempotent across Inertia navigations when the public Reverb config hasn't changed.
 * - Dynamically imports `pusher-js` ONLY when Reverb is actually enabled so installs with
 *   `BROADCAST_CONNECTION=discard` never download the WebSocket client bundle.
 * - Cleanly disconnects and degrades to `'disabled'` when `config.enabled` is `false`
 *   (e.g., `BROADCAST_CONNECTION=discard`, guest pages, or after logout).
 */
export function configureRealtime(
    config?: SharedReverbConfig | null,
    deps: RealtimeDependencies = {},
): boolean {
    if (!isReverbConfigEnabled(config)) {
        disconnectRealtime();
        return false;
    }

    const nextSig = configSignature(config);
    if (realtimeEnabled && activeConfigSignature === nextSig && activeInstance) {
        return true;
    }
    if (!deps.PusherCtor && pendingConfigSignature === nextSig) {
        return true;
    }

    // Tear down any previous connection before reconfiguring (echo-react does not auto-disconnect).
    disconnectRealtime();

    const syncPusherCtor = deps.PusherCtor ?? cachedPusherCtor;
    if (syncPusherCtor) {
        return initializeEchoWithPusher(config, nextSig, syncPusherCtor, deps.fetchImpl);
    }

    // Reverb is enabled in production and `pusher-js` has not yet been loaded: fetch it lazily
    // in a separate chunk so default `BROADCAST_CONNECTION=discard` pages pay zero WebSocket JS.
    const loadSeq = pendingLoadSeq;
    pendingConfigSignature = nextSig;
    emitStatus('connecting');

    const loadPusher =
        deps.loadPusher ?? (() => import('pusher-js').then((mod) => mod.default));

    void loadPusher()
        .then((LoadedPusher) => {
            cachedPusherCtor = LoadedPusher;
            if (pendingLoadSeq !== loadSeq || pendingConfigSignature !== nextSig) {
                return;
            }
            initializeEchoWithPusher(config, nextSig, LoadedPusher, deps.fetchImpl);
        })
        .catch((error: unknown) => {
            if (pendingLoadSeq !== loadSeq) {
                return;
            }
            console.warn(
                '[Stoke Realtime] Failed to load pusher-js chunk; falling back to polling:',
                error,
            );
            disconnectRealtime();
        });

    return true;
}

/** Returns `true` when Reverb is configured and actively managed by Stoke's realtime layer. */
export function isRealtimeEnabled(): boolean {
    return realtimeEnabled && activeInstance !== null;
}

/** Returns the active Echo instance if Reverb is enabled, or `null` when disabled. */
export function getRealtimeEcho(): Echo<'reverb'> | null {
    return isRealtimeEnabled() ? activeInstance : null;
}

/** Returns the current realtime connection status (`'disabled'` when Reverb is off). */
export function getRealtimeStatus(): RealtimeStatus {
    return realtimeStatus;
}

/** Subscribes to active Echo instance creation/teardown (including async lazy `pusher-js` readiness). */
export function subscribeRealtimeEcho(listener: () => void): () => void {
    instanceListeners.add(listener);
    return () => {
        instanceListeners.delete(listener);
    };
}

/**
 * React hook returning the active Echo instance (re-rendering automatically when lazy
 * `pusher-js` finishes loading or when Reverb disconnects).
 */
export function useRealtimeEcho(): Echo<'reverb'> | null {
    return useSyncExternalStore(
        subscribeRealtimeEcho,
        getRealtimeEcho,
        () => null,
    );
}

/** Subscribes to realtime status changes; returns an unsubscribe function. */
export function subscribeRealtimeStatus(listener: StatusListener): () => void {
    statusListeners.add(listener);
    return () => {
        statusListeners.delete(listener);
    };
}

/**
 * Returns `true` when Reverb is disabled, disconnected, or failed — signalling CP views
 * to gracefully degrade to HTTP polling.
 */
export function shouldUsePollingFallback(status: RealtimeStatus = realtimeStatus): boolean {
    return status === 'disabled' || status === 'disconnected' || status === 'failed';
}

/**
 * Returns the active Reverb/Pusher socket ID (`^\d+\.\d+$`) for `X-Socket-ID` / `.to_others()`,
 * or `null` when Reverb is disabled, not yet connected, or reports a non-Pusher ID.
 */
export function getRealtimeSocketId(): string | null {
    if (!isRealtimeEnabled() || !activeInstance) {
        return null;
    }
    const id = activeInstance.socketId();
    if (typeof id === 'string' && VALID_SOCKET_ID_RE.test(id)) {
        return id;
    }
    return null;
}

/**
 * React hook returning the live Reverb connection status (`'disabled'` when off).
 */
export function useRealtimeStatus(): RealtimeStatus {
    return useSyncExternalStore(
        subscribeRealtimeStatus,
        getRealtimeStatus,
        () => 'disabled',
    );
}

/**
 * React hook for graceful HTTP polling fallback whenever Reverb is disabled,
 * disconnected, or unreachable (`T5.1`).
 *
 * Automatically pauses the interval while WebSockets are `'connected'`, `'connecting'`,
 * or `'reconnecting'`, and resumes immediately if the connection drops or fails.
 */
export function usePollingFallback(
    callback: () => void | Promise<void>,
    intervalMs: number,
    enabled: boolean = true,
): { status: RealtimeStatus; isPolling: boolean } {
    const status = useRealtimeStatus();
    const isPolling = enabled && intervalMs > 0 && shouldUsePollingFallback(status);
    const callbackRef = useRef(callback);

    useEffect(() => {
        callbackRef.current = callback;
    }, [callback]);

    useEffect(() => {
        if (!isPolling) {
            return undefined;
        }
        const timer = globalThis.setInterval(() => {
            void callbackRef.current();
        }, intervalMs);
        return () => {
            globalThis.clearInterval(timer);
        };
    }, [isPolling, intervalMs]);

    return { status, isPolling };
}

/**
 * Creates Inertia v3 `LiveOptions` backed by Stoke's guarded Echo transport.
 *
 * Unlike `@inertiajs/react/echo`'s default `echo()` adapter, this transport NEVER throws
 * during a page swap when Reverb is disabled (`BROADCAST_CONNECTION=discard` or guest pages),
 * instead reporting offline status (`false`) and safely no-oping subscriptions so views
 * degrade cleanly to HTTP polling.
 */
export function createStokeLiveOptions(
    options: Omit<LiveOptions, 'transport'> = {},
): LiveOptions {
    const echoTransport = createEchoTransport({
        echo: () => {
            const instance = getRealtimeEcho();
            if (!instance) {
                throw new Error('Reverb realtime transport is disabled.');
            }
            return instance as unknown as EchoInstance;
        },
        echoIsConfigured: isRealtimeEnabled,
    });

    const guardedTransport: LiveTransport = {
        subscribe(channel: LiveChannel, event: string, handler: LiveEventHandler) {
            if (!isRealtimeEnabled()) {
                if (pendingConfigSignature !== null) {
                    let attachedUnsub: (() => void) | null = null;
                    let cancelled = false;
                    const entry: PendingLiveSubscription = {
                        transport: echoTransport,
                        channel,
                        event,
                        handler,
                        attach: (unsub) => {
                            if (cancelled) {
                                unsub();
                            } else {
                                attachedUnsub = unsub;
                            }
                        },
                    };
                    pendingLiveSubscriptions.add(entry);
                    return () => {
                        cancelled = true;
                        pendingLiveSubscriptions.delete(entry);
                        attachedUnsub?.();
                        attachedUnsub = null;
                    };
                }
                return () => {};
            }
            try {
                return echoTransport.subscribe(channel, event, handler);
            } catch (error) {
                console.warn(
                    `[Stoke Realtime] Live prop subscription skipped for "${channel.name}":`,
                    error,
                );
                return () => {};
            }
        },
        socketId: () => getRealtimeSocketId(),
        onStatusChange(callback: (connected: boolean) => void) {
            callback(getRealtimeStatus() === 'connected');
            return subscribeRealtimeStatus((nextStatus) => {
                callback(nextStatus === 'connected');
            });
        },
    };

    return {
        transport: guardedTransport,
        ...options,
    };
}

/**
 * Extracts initial `props.reverb` from Inertia's initial server-rendered page JSON
 * (`<script data-page="app">` or `#app[data-page]`) so Reverb can initialize before
 * `createInertiaApp` subscribes to initial live props.
 */
export function readInitialReverbConfigFromDom(): SharedReverbConfig | undefined {
    if (typeof document === 'undefined') {
        return undefined;
    }

    try {
        const scriptEl = document.querySelector<HTMLScriptElement>('script[data-page="app"]');
        const rawJson =
            scriptEl?.textContent?.trim() ||
            document.getElementById('app')?.getAttribute('data-page')?.trim();
        if (!rawJson) {
            return undefined;
        }
        const parsed = JSON.parse(rawJson) as {
            props?: { reverb?: SharedReverbConfig };
        };
        return parsed?.props?.reverb;
    } catch {
        return undefined;
    }
}

/** Resets internal realtime state between Vitest runs. */
export function resetRealtimeForTests(): void {
    disconnectRealtime();
    cachedPusherCtor = null;
    statusListeners.clear();
    instanceListeners.clear();
}
