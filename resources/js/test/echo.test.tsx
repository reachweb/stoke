import { act, render, screen } from '@testing-library/react';
import type Pusher from 'pusher-js';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { buildCsrfHeaders, buildJsonHeaders } from '@/lib/csrf';
import {
    STOKE_EVENTS,
    configureRealtime,
    createBroadcastAuthHandler,
    createStokeLiveOptions,
    disconnectRealtime,
    getRealtimeEcho,
    getRealtimeSocketId,
    getRealtimeStatus,
    isRealtimeEnabled,
    readInitialReverbConfigFromDom,
    resetRealtimeForTests,
    resolveSafeAuthEndpoint,
    shouldUsePollingFallback,
    subscribeRealtimeEcho,
    usePollingFallback,
    useRealtimeStatus,
    type BroadcastAuthPayload,
} from '@/lib/echo';
import type { SharedReverbConfig } from '@/types/inertia';

interface MockChannel {
    name: string;
    handlers: Map<string, Set<(payload: unknown) => void>>;
    bind: ReturnType<typeof vi.fn>;
    unbind: ReturnType<typeof vi.fn>;
    emit: (event: string, payload: unknown) => void;
}

class MockPusher {
    static instances: MockPusher[] = [];

    readonly key: string;
    readonly options: Record<string, unknown>;
    readonly subscribedChannels = new Map<string, MockChannel>();
    readonly connectionListeners = new Map<string, Set<() => void>>();
    disconnected = false;

    connection = {
        state: 'connecting',
        socket_id: undefined as string | undefined,
        bind: vi.fn((event: string, cb: () => void) => {
            const set = this.connectionListeners.get(event) ?? new Set();
            set.add(cb);
            this.connectionListeners.set(event, set);
        }),
        unbind: vi.fn((event: string, cb: () => void) => {
            this.connectionListeners.get(event)?.delete(cb);
        }),
    };

    channels = {
        channels: {} as Record<string, { trigger: ReturnType<typeof vi.fn> }>,
    };

    constructor(key: string, options: Record<string, unknown>) {
        this.key = key;
        this.options = options;
        MockPusher.instances.push(this);
    }

    subscribe = vi.fn((name: string) => {
        const existing = this.subscribedChannels.get(name);
        if (existing) {
            return existing;
        }
        const handlers = new Map<string, Set<(payload: unknown) => void>>();
        const channel: MockChannel = {
            name,
            handlers,
            bind: vi.fn((event: string, cb: (payload: unknown) => void) => {
                const set = handlers.get(event) ?? new Set();
                set.add(cb);
                handlers.set(event, set);
            }),
            unbind: vi.fn((event: string, cb?: (payload: unknown) => void) => {
                if (!cb) {
                    handlers.delete(event);
                    return;
                }
                handlers.get(event)?.delete(cb);
            }),
            emit: (event: string, payload: unknown) => {
                handlers.get(event)?.forEach((cb) => cb(payload));
            },
        };
        this.subscribedChannels.set(name, channel);
        this.channels.channels[name] = { trigger: vi.fn() };
        return channel;
    });

    unsubscribe = vi.fn((name: string) => {
        this.subscribedChannels.delete(name);
        delete this.channels.channels[name];
    });

    disconnect = vi.fn(() => {
        this.disconnected = true;
        this.setState('disconnected', undefined);
    });

    setState(state: string, socketId?: string): void {
        this.connection.state = state;
        this.connection.socket_id = socketId;
        this.connectionListeners.get('state_change')?.forEach((cb) => cb());
        if (state === 'connected') {
            this.connectionListeners.get('connected')?.forEach((cb) => cb());
        } else if (state === 'disconnected') {
            this.connectionListeners.get('disconnected')?.forEach((cb) => cb());
        }
    }
}

const ENABLED_REVERB: SharedReverbConfig = {
    enabled: true,
    key: 'stoke-public-key',
    wsHost: '127.0.0.1',
    wsPort: 8080,
    wssPort: 8080,
    wsPath: '',
    forceTls: false,
    authEndpoint: '/broadcasting/auth',
};

const DISABLED_REVERB: SharedReverbConfig = {
    enabled: false,
    key: null,
    wsHost: null,
    wsPort: null,
    wssPort: null,
    wsPath: '',
    forceTls: false,
    authEndpoint: '/broadcasting/auth',
};

function clearDomState(): void {
    document.cookie = 'XSRF-TOKEN=; expires=Thu, 01 Jan 1970 00:00:00 GMT; path=/';
    document.head.querySelectorAll('meta[name="csrf-token"]').forEach((el) => el.remove());
    document.body.querySelectorAll('script[data-page="app"]').forEach((el) => el.remove());
}

function PollingProbe({
    onPoll,
    intervalMs = 5000,
    enabled = true,
}: {
    onPoll: () => void;
    intervalMs?: number;
    enabled?: boolean;
}) {
    const status = useRealtimeStatus();
    const { isPolling } = usePollingFallback(onPoll, intervalMs, enabled);
    return (
        <div>
            <span data-testid="rt-status">{status}</span>
            <span data-testid="rt-polling">{isPolling ? 'polling' : 'live'}</span>
        </div>
    );
}

describe('Stoke Reverb Echo client & graceful degradation (T5.1)', () => {
    beforeEach(() => {
        MockPusher.instances = [];
        resetRealtimeForTests();
        clearDomState();
    });

    afterEach(() => {
        vi.useRealTimers();
        resetRealtimeForTests();
        clearDomState();
    });

    it('uses leading dots on all canonical dotted Stoke broadcast event names', () => {
        for (const eventName of Object.values(STOKE_EVENTS)) {
            expect(eventName.startsWith('.')).toBe(true);
        }
    });

    it('degrades cleanly to disabled/polling mode when Reverb is disabled or incomplete', () => {
        expect(configureRealtime(DISABLED_REVERB)).toBe(false);
        expect(isRealtimeEnabled()).toBe(false);
        expect(getRealtimeStatus()).toBe('disabled');
        expect(shouldUsePollingFallback()).toBe(true);
        expect(getRealtimeSocketId()).toBeNull();
        expect(MockPusher.instances).toHaveLength(0);

        // Missing key or host also degrades cleanly without constructing Pusher.
        expect(configureRealtime({ ...ENABLED_REVERB, key: '   ' })).toBe(false);
        expect(configureRealtime({ ...ENABLED_REVERB, wsHost: null })).toBe(false);
        expect(MockPusher.instances).toHaveLength(0);

        // Guarded Inertia live transport never throws when Reverb is disabled.
        const liveOptions = createStokeLiveOptions();
        const transport = liveOptions.transport;
        expect('subscribe' in transport).toBe(true);
        if ('subscribe' in transport) {
            const onStatus = vi.fn();
            const stopStatus = transport.onStatusChange?.(onStatus);
            expect(onStatus).toHaveBeenCalledWith(false);
            expect(transport.socketId?.()).toBeNull();

            const unsubscribe = transport.subscribe(
                { name: 'cp.ai.inbox', type: 'private' },
                'mcp.action.logged',
                vi.fn(),
            );
            expect(() => unsubscribe()).not.toThrow();
            stopStatus?.();
        }
    });

    it('configures Reverb with exact options, validates socket IDs, and tracks live connection state', () => {
        const configured = configureRealtime(
            {
                ...ENABLED_REVERB,
                wsPath: '/reverb',
                forceTls: true,
                wsPort: 9443,
                wssPort: 9443,
            },
            { PusherCtor: MockPusher as unknown as typeof Pusher },
        );

        expect(configured).toBe(true);
        expect(isRealtimeEnabled()).toBe(true);
        expect(MockPusher.instances).toHaveLength(1);

        const pusher = MockPusher.instances[0]!;
        expect(pusher.key).toBe('stoke-public-key');
        expect(pusher.options).toMatchObject({
            broadcaster: 'reverb',
            wsHost: '127.0.0.1',
            wsPort: 9443,
            wssPort: 9443,
            wsPath: '/reverb',
            forceTLS: true,
            enabledTransports: ['ws', 'wss'],
            namespace: false,
            withoutInterceptors: true,
        });
        expect(typeof (pusher.options.channelAuthorization as { customHandler?: unknown })?.customHandler).toBe(
            'function',
        );

        // Connecting state does not yet expose a socket ID and does not trigger polling fallback.
        expect(getRealtimeStatus()).toBe('connecting');
        expect(getRealtimeSocketId()).toBeNull();
        expect(shouldUsePollingFallback()).toBe(false);

        // Invalid/fake socket IDs are strictly rejected (never sent in X-Socket-ID).
        pusher.setState('connected', 'fake-socket-id');
        expect(getRealtimeStatus()).toBe('connected');
        expect(getRealtimeSocketId()).toBeNull();

        // Valid Pusher socket ID passes through cleanly.
        pusher.setState('connected', '42109.88317');
        expect(getRealtimeSocketId()).toBe('42109.88317');

        // Re-running configureRealtime with identical props is idempotent (no reconnect).
        expect(
            configureRealtime(
                {
                    ...ENABLED_REVERB,
                    wsPath: '/reverb',
                    forceTls: true,
                    wsPort: 9443,
                    wssPort: 9443,
                },
                { PusherCtor: MockPusher as unknown as typeof Pusher },
            ),
        ).toBe(true);
        expect(MockPusher.instances).toHaveLength(1);

        // Live transport delegates cleanly to Echo and relays events + connection status.
        const liveOptions = createStokeLiveOptions();
        const transport = liveOptions.transport;
        const onStatus = vi.fn();
        const onEvent = vi.fn();
        expect('subscribe' in transport).toBe(true);
        if ('subscribe' in transport) {
            const stopStatus = transport.onStatusChange?.(onStatus);
            expect(onStatus).toHaveBeenLastCalledWith(true);
            expect(transport.socketId?.()).toBe('42109.88317');

            const unsubscribe = transport.subscribe(
                { name: 'cp.ai.inbox', type: 'private' },
                'mcp.action.logged',
                onEvent,
            );
            const channel = pusher.subscribedChannels.get('private-cp.ai.inbox');
            expect(channel).toBeDefined();
            channel?.emit('mcp.action.logged', { action: 'mcp.tool.upsert_entry' });
            expect(onEvent).toHaveBeenCalledWith({ action: 'mcp.tool.upsert_entry' });

            // Dropping connection notifies Inertia and turns polling fallback back on.
            pusher.setState('unavailable', undefined);
            expect(getRealtimeStatus()).toBe('failed');
            expect(shouldUsePollingFallback()).toBe(true);
            expect(onStatus).toHaveBeenLastCalledWith(false);

            unsubscribe();
            expect(pusher.unsubscribe).toHaveBeenCalledWith('private-cp.ai.inbox');
            stopStatus?.();
        }

        // Disabling Reverb (e.g., after CP logout) disconnects the active socket cleanly.
        expect(configureRealtime(DISABLED_REVERB)).toBe(false);
        expect(pusher.disconnect).toHaveBeenCalledTimes(1);
        expect(isRealtimeEnabled()).toBe(false);
        expect(getRealtimeStatus()).toBe('disabled');
        expect(getRealtimeSocketId()).toBeNull();
    });

    it('pauses usePollingFallback while Reverb is connected and resumes automatically when disconnected or disabled', () => {
        vi.useFakeTimers();
        const onPoll = vi.fn();

        // Starts disabled -> polling active immediately.
        render(<PollingProbe onPoll={onPoll} intervalMs={1000} />);
        expect(screen.getByTestId('rt-status')).toHaveTextContent('disabled');
        expect(screen.getByTestId('rt-polling')).toHaveTextContent('polling');

        act(() => {
            vi.advanceTimersByTime(2500);
        });
        expect(onPoll).toHaveBeenCalledTimes(2);

        // Configure & connect Reverb -> polling pauses automatically.
        act(() => {
            configureRealtime(ENABLED_REVERB, {
                PusherCtor: MockPusher as unknown as typeof Pusher,
            });
            MockPusher.instances[0]!.setState('connected', '999.111');
        });
        expect(screen.getByTestId('rt-status')).toHaveTextContent('connected');
        expect(screen.getByTestId('rt-polling')).toHaveTextContent('live');

        act(() => {
            vi.advanceTimersByTime(5000);
        });
        expect(onPoll).toHaveBeenCalledTimes(2);

        // Reverb server becomes unavailable -> polling resumes automatically.
        act(() => {
            MockPusher.instances[0]!.setState('unavailable', undefined);
        });
        expect(screen.getByTestId('rt-status')).toHaveTextContent('failed');
        expect(screen.getByTestId('rt-polling')).toHaveTextContent('polling');

        act(() => {
            vi.advanceTimersByTime(2100);
        });
        expect(onPoll).toHaveBeenCalledTimes(4);

        act(() => {
            disconnectRealtime();
        });
        expect(screen.getByTestId('rt-status')).toHaveTextContent('disabled');
    });

    it('prefers live X-XSRF-TOKEN over stale meta csrf-token and handles auth errors cleanly', async () => {
        // Set both a stale <meta name="csrf-token"> and a fresh XSRF-TOKEN cookie.
        const meta = document.createElement('meta');
        meta.name = 'csrf-token';
        meta.content = 'stale-meta-token';
        document.head.appendChild(meta);
        document.cookie = `XSRF-TOKEN=${encodeURIComponent('fresh-encrypted-xsrf')}; path=/`;

        expect(buildCsrfHeaders()).toEqual({ 'X-XSRF-TOKEN': 'fresh-encrypted-xsrf' });
        expect(buildJsonHeaders()).not.toHaveProperty('X-CSRF-TOKEN');

        const fetchMock = vi.fn<typeof fetch>().mockResolvedValue(
            new Response(
                JSON.stringify({
                    auth: 'stoke-public-key:deadbeef',
                    channel_data: '{"user_id":"1","user_info":{"id":1}}',
                }),
                { status: 200, headers: { 'Content-Type': 'application/json' } },
            ),
        );

        const handler = createBroadcastAuthHandler('/broadcasting/auth', fetchMock);
        const result = await new Promise<{
            error: Error | null;
            data: BroadcastAuthPayload | null;
        }>((resolve) => {
            handler(
                { socketId: '123.456', channelName: 'presence-cp.entry.articles.01J1' },
                (error, data) => resolve({ error, data }),
            );
        });

        expect(result.error).toBeNull();
        expect(result.data).toEqual({
            auth: 'stoke-public-key:deadbeef',
            channel_data: '{"user_id":"1","user_info":{"id":1}}',
        });

        expect(fetchMock).toHaveBeenCalledTimes(1);
        const [url, init] = fetchMock.mock.calls[0]!;
        expect(url).toBe('/broadcasting/auth');
        expect(init?.method).toBe('POST');
        expect(init?.credentials).toBe('same-origin');
        expect(init?.headers).toMatchObject({
            'X-XSRF-TOKEN': 'fresh-encrypted-xsrf',
            'Content-Type': 'application/json',
        });
        expect(init?.headers).not.toHaveProperty('X-CSRF-TOKEN');
        expect(JSON.parse(String(init?.body))).toEqual({
            socket_id: '123.456',
            channel_name: 'presence-cp.entry.articles.01J1',
        });

        // Falls back to X-CSRF-TOKEN when XSRF-TOKEN cookie is absent.
        document.cookie = 'XSRF-TOKEN=; expires=Thu, 01 Jan 1970 00:00:00 GMT; path=/';
        expect(buildCsrfHeaders()).toEqual({ 'X-CSRF-TOKEN': 'stale-meta-token' });

        // Rejects malformed socket ID without issuing a network request.
        const badSocketResult = await new Promise<{
            error: Error | null;
            data: BroadcastAuthPayload | null;
        }>((resolve) => {
            handler(
                { socketId: 'fake-socket-id', channelName: 'private-cp.ai.inbox' },
                (error, data) => resolve({ error, data }),
            );
        });
        expect(badSocketResult.error).toBeInstanceOf(Error);
        expect(badSocketResult.data).toBeNull();
        expect(fetchMock).toHaveBeenCalledTimes(1);

        // Surfaces 403 authorization failures cleanly.
        const deniedFetch = vi
            .fn<typeof fetch>()
            .mockResolvedValue(new Response('Forbidden', { status: 403 }));
        const deniedHandler = createBroadcastAuthHandler('/broadcasting/auth', deniedFetch);
        const deniedResult = await new Promise<{
            error: Error | null;
            data: BroadcastAuthPayload | null;
        }>((resolve) => {
            deniedHandler(
                { socketId: '123.456', channelName: 'private-cp.ai.inbox' },
                (error, data) => resolve({ error, data }),
            );
        });
        expect(deniedResult.error?.message).toContain('403');
        expect(deniedResult.data).toBeNull();
    });

    it('restricts authEndpoint to same-origin relative paths and parses initial DOM page props safely', () => {
        expect(resolveSafeAuthEndpoint('/broadcasting/auth')).toBe('/broadcasting/auth');
        expect(resolveSafeAuthEndpoint('/cp/broadcasting/auth')).toBe('/cp/broadcasting/auth');
        expect(resolveSafeAuthEndpoint('https://evil.example/auth')).toBe('/broadcasting/auth');
        expect(resolveSafeAuthEndpoint('//evil.example/auth')).toBe('/broadcasting/auth');
        expect(resolveSafeAuthEndpoint('')).toBe('/broadcasting/auth');

        const script = document.createElement('script');
        script.type = 'application/json';
        script.setAttribute('data-page', 'app');
        script.textContent = JSON.stringify({
            component: 'Dashboard',
            props: { reverb: ENABLED_REVERB },
        });
        document.body.appendChild(script);
        expect(readInitialReverbConfigFromDom()).toEqual(ENABLED_REVERB);

        script.textContent = '{invalid-json';
        expect(readInitialReverbConfigFromDom()).toBeUndefined();
    });

    it('queues and flushes live subscriptions across async pusher-js chunk loading, honors pre-flush cancellation, and recovers on chunk error', async () => {
        let resolveChunk!: (ctor: typeof Pusher) => void;
        const chunkPromise = new Promise<typeof Pusher>((resolve) => {
            resolveChunk = resolve;
        });

        const instanceEvents: Array<boolean> = [];
        const stopInstanceListen = subscribeRealtimeEcho(() => {
            instanceEvents.push(getRealtimeEcho() !== null);
        });

        expect(
            configureRealtime(ENABLED_REVERB, {
                loadPusher: () => chunkPromise,
            }),
        ).toBe(true);
        expect(getRealtimeStatus()).toBe('connecting');
        expect(getRealtimeEcho()).toBeNull();

        // Subscriptions registered while the lazy chunk is in flight are queued per transport.
        const liveOptions = createStokeLiveOptions();
        const transport = liveOptions.transport;
        expect('subscribe' in transport).toBe(true);
        const onActiveEvent = vi.fn();
        const onCancelledEvent = vi.fn();
        let unsubActive: (() => void) | undefined;
        if ('subscribe' in transport) {
            unsubActive = transport.subscribe(
                { name: 'cp.ai.inbox', type: 'private' },
                '.mcp.action.logged',
                onActiveEvent,
            );
            const unsubCancelled = transport.subscribe(
                { name: 'cp.cancelled', type: 'private' },
                '.entry.saved',
                onCancelledEvent,
            );
            // Cancel before chunk resolves: must never subscribe on flush.
            unsubCancelled();
        }

        // Resolve the lazy chunk and verify flush + instance listener notification.
        resolveChunk(MockPusher as unknown as typeof Pusher);
        await Promise.resolve();
        await Promise.resolve();

        expect(isRealtimeEnabled()).toBe(true);
        expect(getRealtimeEcho()).not.toBeNull();
        expect(instanceEvents).toEqual([true]);

        const pusher = MockPusher.instances[0]!;
        expect(pusher.subscribedChannels.has('private-cp.ai.inbox')).toBe(true);
        expect(pusher.subscribedChannels.has('private-cp.cancelled')).toBe(false);
        pusher.subscribedChannels.get('private-cp.ai.inbox')?.emit('mcp.action.logged', { ok: true });
        expect(onActiveEvent).toHaveBeenCalledWith({ ok: true });
        expect(onCancelledEvent).not.toHaveBeenCalled();

        unsubActive?.();
        expect(pusher.unsubscribe).toHaveBeenCalledWith('private-cp.ai.inbox');
        stopInstanceListen();

        // Reset clears cachedPusherCtor so a subsequent chunk import failure degrades cleanly.
        resetRealtimeForTests();
        const warnSpy = vi.spyOn(console, 'warn').mockImplementation(() => {});
        try {
            expect(
                configureRealtime(ENABLED_REVERB, {
                    loadPusher: () => Promise.reject(new Error('network offline')),
                }),
            ).toBe(true);
            await Promise.resolve();
            await Promise.resolve();
            expect(isRealtimeEnabled()).toBe(false);
            expect(getRealtimeStatus()).toBe('disabled');
        } finally {
            warnSpy.mockRestore();
        }
    });
});
