import { toast } from 'sonner';

export const CSRF_ERROR_HEADER = 'x-csrf-error';
export const CSRF_MISMATCH_VALUE = 'token-mismatch';
export const CSRF_TOAST_ID = 'stoke-csrf-mismatch';

const MUTATING_METHODS = new Set(['POST', 'PUT', 'PATCH', 'DELETE']);

const inFlightRefreshes = new Map<string, Promise<boolean>>();

/**
 * Reads the Laravel `XSRF-TOKEN` cookie (URL-decoded) or `<meta name="csrf-token">` tag
 * so non-Inertia JSON `fetch` mutations (e.g., SlideoutDrawer PUT/POST saves and inline
 * term creation) pass `PreventRequestForgery` cleanly without disabling CSRF protection.
 */
export function readCsrfToken(): { xsrfCookie: string | null; metaToken: string | null } {
    if (typeof document === 'undefined') {
        return { xsrfCookie: null, metaToken: null };
    }

    let xsrfCookie: string | null = null;
    const rawCookies = document.cookie ? document.cookie.split(';') : [];
    for (const part of rawCookies) {
        const trimmed = part.trim();
        if (trimmed.startsWith('XSRF-TOKEN=')) {
            const rawVal = trimmed.slice('XSRF-TOKEN='.length);
            try {
                xsrfCookie = decodeURIComponent(rawVal);
            } catch {
                xsrfCookie = rawVal;
            }
            break;
        }
    }

    const metaToken =
        document
            .querySelector<HTMLMetaElement>('meta[name="csrf-token"]')
            ?.getAttribute('content')
            ?.trim() || null;

    return { xsrfCookie, metaToken };
}

/**
 * Builds Laravel CSRF request headers, preferring the live `XSRF-TOKEN` cookie (`X-XSRF-TOKEN`)
 * over the initial HTML `<meta name="csrf-token">` tag (`X-CSRF-TOKEN`).
 *
 * `PreventRequestForgery` evaluates `X-CSRF-TOKEN` before `X-XSRF-TOKEN`, so sending both headers
 * simultaneously would fail with `403` (`X-CSRF-Error: token-mismatch`) after a session token
 * rotation (e.g., login or setup) without a full document reload.
 */
export function buildCsrfHeaders(): Record<string, string> {
    const { xsrfCookie, metaToken } = readCsrfToken();
    if (xsrfCookie) {
        return { 'X-XSRF-TOKEN': xsrfCookie };
    }
    if (metaToken) {
        return { 'X-CSRF-TOKEN': metaToken };
    }
    return {};
}

/**
 * Builds standard JSON request headers carrying Laravel CSRF protection headers.
 */
export function buildJsonHeaders(extra: Record<string, string> = {}): Record<string, string> {
    return {
        Accept: 'application/json',
        'Content-Type': 'application/json',
        'X-Requested-With': 'XMLHttpRequest',
        ...buildCsrfHeaders(),
        ...extra,
    };
}

/**
 * Returns `true` when a `fetch` `Response` is a Laravel `PreventRequestForgery` rejection
 * (`403 Forbidden` with `X-CSRF-Error: token-mismatch`), distinct from RBAC or preview-token 403s.
 */
export function isCsrfMismatchResponse(
    response: Pick<Response, 'status' | 'headers'> | null | undefined,
): boolean {
    if (!response || response.status !== 403) {
        return false;
    }
    const headerVal = response.headers?.get(CSRF_ERROR_HEADER);
    return headerVal?.trim().toLowerCase() === CSRF_MISMATCH_VALUE;
}

/**
 * Returns `true` when an Inertia `httpException` payload carries `403` + `X-CSRF-Error: token-mismatch`.
 */
export function isCsrfMismatchHttpException(
    response:
        | {
              status?: number;
              headers?: Record<string, string | undefined> | Headers;
          }
        | null
        | undefined,
): boolean {
    if (!response || response.status !== 403 || !response.headers) {
        return false;
    }
    if (typeof (response.headers as Headers).get === 'function') {
        const val = (response.headers as Headers).get(CSRF_ERROR_HEADER);
        return val?.trim().toLowerCase() === CSRF_MISMATCH_VALUE;
    }
    for (const [key, value] of Object.entries(response.headers)) {
        if (key.toLowerCase() === CSRF_ERROR_HEADER && typeof value === 'string') {
            return value.trim().toLowerCase() === CSRF_MISMATCH_VALUE;
        }
    }
    return false;
}

function isSafeSameOriginRelativePath(trimmed: string): boolean {
    if (
        !trimmed.startsWith('/') ||
        trimmed.startsWith('//') ||
        trimmed.includes('\\') ||
        trimmed.includes('://') ||
        /[\u0000-\u001f\u007f]/.test(trimmed)
    ) {
        return false;
    }
    if (
        typeof window !== 'undefined' &&
        window.location?.origin &&
        window.location.origin !== 'null'
    ) {
        try {
            return new URL(trimmed, window.location.origin).origin === window.location.origin;
        } catch {
            return false;
        }
    }
    return true;
}

export function sanitizeRelativeCpPrefix(raw?: string | null): string {
    const trimmed = (raw ?? '').trim().replace(/\/+$/, '');
    if (trimmed && isSafeSameOriginRelativePath(trimmed)) {
        return trimmed;
    }
    return '/cp';
}

/**
 * Reads the mounted Control Panel prefix from Inertia's initial DOM page JSON (defaulting to `/cp`).
 */
export function resolveCpPrefixFromDom(): string {
    if (typeof document === 'undefined') {
        return '/cp';
    }
    try {
        const scriptEl = document.querySelector<HTMLScriptElement>('script[data-page="app"]');
        const rawJson =
            scriptEl?.textContent?.trim() ||
            document.getElementById('app')?.getAttribute('data-page')?.trim();
        if (!rawJson) {
            return '/cp';
        }
        const parsed = JSON.parse(rawJson) as {
            props?: { brand?: { cpPrefix?: string } };
        };
        return sanitizeRelativeCpPrefix(parsed?.props?.brand?.cpPrefix);
    } catch {
        return '/cp';
    }
}

/**
 * Resolves the lightweight, non-cacheable `GET {cpPrefix}/csrf` ping URL that refreshes
 * Laravel's `XSRF-TOKEN` cookie without triggering auth redirects or database queries.
 */
export function resolveCsrfPingUrl(cpPrefix?: string): string {
    const prefix = cpPrefix ? sanitizeRelativeCpPrefix(cpPrefix) : resolveCpPrefixFromDom();
    return `${prefix}/csrf`;
}

export interface CsrfToastOptions {
    refreshed?: boolean;
    onReload?: () => void;
}

/**
 * Surfaces a non-destructive, deduplicated Sonner warning toast when a CSRF token mismatch
 * cannot be recovered transparently — preserving all unsaved editor form state.
 */
export function notifyCsrfMismatchToast(options: CsrfToastOptions = {}): void {
    const onReload =
        options.onReload ??
        (() => {
            if (typeof window !== 'undefined' && typeof window.location?.reload === 'function') {
                window.location.reload();
            }
        });

    if (options.refreshed) {
        toast.warning('Security token refreshed.', {
            id: CSRF_TOAST_ID,
            description:
                'Your unsaved changes are intact — try your action again, or reload if your session signed out.',
            action: {
                label: 'Reload',
                onClick: onReload,
            },
        });
        return;
    }

    toast.warning('Your session security token expired.', {
        id: CSRF_TOAST_ID,
        description:
            'Your unsaved changes are still on this page. Reload to refresh your session and continue.',
        action: {
            label: 'Reload',
            onClick: onReload,
        },
    });
}

export interface RefreshCsrfOptions {
    pingUrl?: string;
    cpPrefix?: string;
    fetchImpl?: typeof fetch;
    signal?: AbortSignal;
}

/**
 * Issues a lightweight `GET {cpPrefix}/csrf` request so Laravel's `PreventRequestForgery`
 * middleware emits a fresh `XSRF-TOKEN` cookie. Deduplicates concurrent default refreshes
 * per resolved ping URL.
 */
export async function refreshCsrfToken(options: RefreshCsrfOptions = {}): Promise<boolean> {
    const doFetch = options.fetchImpl ?? globalThis.fetch;
    if (typeof doFetch !== 'function') {
        return false;
    }

    const pingUrl = options.pingUrl ?? resolveCsrfPingUrl(options.cpPrefix);
    const useSharedDedupe =
        (!options.fetchImpl || options.fetchImpl === globalThis.fetch) && !options.signal;
    if (useSharedDedupe) {
        const existing = inFlightRefreshes.get(pingUrl);
        if (existing) {
            return existing;
        }
    }

    const run = (async () => {
        try {
            const res = await doFetch(pingUrl, {
                method: 'GET',
                credentials: 'same-origin',
                cache: 'no-store',
                headers: {
                    'X-Requested-With': 'XMLHttpRequest',
                },
                signal: options.signal,
            });
            return res.status === 204 && !res.redirected;
        } catch {
            return false;
        }
    })();

    if (!useSharedDedupe) {
        return run;
    }

    const tracked = run.finally(() => {
        if (inFlightRefreshes.get(pingUrl) === tracked) {
            inFlightRefreshes.delete(pingUrl);
        }
    });
    inFlightRefreshes.set(pingUrl, tracked);
    return tracked;
}

export function isSameOriginRequest(input: RequestInfo | URL): boolean {
    const rawUrl =
        typeof input === 'string'
            ? input
            : input instanceof URL
              ? input.href
              : typeof Request !== 'undefined' && input instanceof Request
                ? input.url
                : '';

    const trimmed = rawUrl.trim();
    if (!trimmed || trimmed.includes('\\') || /[\u0000-\u001f\u007f]/.test(trimmed)) {
        return false;
    }
    if (
        typeof window !== 'undefined' &&
        window.location?.origin &&
        window.location.origin !== 'null'
    ) {
        try {
            const resolved = new URL(trimmed, window.location.origin);
            return resolved.origin === window.location.origin;
        } catch {
            return false;
        }
    }
    return isSafeSameOriginRelativePath(trimmed);
}

async function awaitWithAbort<T>(promise: Promise<T>, signal?: AbortSignal): Promise<T | null> {
    if (!signal) {
        return promise;
    }
    if (signal.aborted) {
        return null;
    }
    return new Promise<T | null>((resolve, reject) => {
        const onAbort = () => resolve(null);
        signal.addEventListener('abort', onAbort, { once: true });
        promise.then(
            (value) => {
                signal.removeEventListener('abort', onAbort);
                resolve(value);
            },
            (err) => {
                signal.removeEventListener('abort', onAbort);
                reject(err);
            },
        );
    });
}

function isReplayableRequest(input: RequestInfo | URL, body: BodyInit | null | undefined): boolean {
    if (typeof Request !== 'undefined' && input instanceof Request && input.body !== null) {
        return false;
    }
    if (body === undefined || body === null) {
        return true;
    }
    if (typeof ReadableStream !== 'undefined' && body instanceof ReadableStream) {
        return false;
    }
    return true;
}

function withFreshCsrfHeaders(
    inputHeaders: HeadersInit | undefined,
    forceRefresh: boolean,
): Record<string, string> {
    const out: Record<string, string> = {};
    if (inputHeaders) {
        if (inputHeaders instanceof Headers) {
            inputHeaders.forEach((value, key) => {
                out[key] = value;
            });
        } else if (Array.isArray(inputHeaders)) {
            for (const [key, value] of inputHeaders) {
                out[key] = value;
            }
        } else {
            Object.assign(out, inputHeaders);
        }
    }

    const hasCsrf = Object.keys(out).some((k) => {
        const lower = k.toLowerCase();
        return lower === 'x-xsrf-token' || lower === 'x-csrf-token';
    });

    if (forceRefresh) {
        for (const key of Object.keys(out)) {
            const lower = key.toLowerCase();
            if (lower === 'x-xsrf-token' || lower === 'x-csrf-token') {
                delete out[key];
            }
        }
    }

    if (forceRefresh || !hasCsrf) {
        Object.assign(out, buildCsrfHeaders());
    }

    return out;
}

export interface CpFetchOptions {
    fetchImpl?: typeof fetch;
    cpPrefix?: string;
    pingUrl?: string;
    notifyOnFailure?: boolean;
    retryOnCsrfMismatch?: boolean;
}

/**
 * Shared Control Panel `fetch` helper with centralized `X-CSRF-Error: token-mismatch` recovery:
 * 1. Attaches `credentials: 'same-origin'` and live CSRF headers on same-origin mutating requests.
 * 2. When Laravel responds with `403` + `X-CSRF-Error: token-mismatch`, refreshes the `XSRF-TOKEN`
 *    cookie via `GET {cpPrefix}/csrf` and transparently retries the mutation once with fresh headers.
 * 3. If the retry still fails CSRF or authentication (e.g., expired session), fires a deduplicated
 *    non-destructive Sonner warning toast with a Reload action while preserving unsaved editor state.
 */
export async function cpFetch(
    input: RequestInfo | URL,
    init: RequestInit = {},
    options: CpFetchOptions = {},
): Promise<Response> {
    const doFetch = options.fetchImpl ?? globalThis.fetch;
    const isRequestObj = typeof Request !== 'undefined' && input instanceof Request;
    const method = (init.method ?? (isRequestObj ? input.method : 'GET')).toUpperCase();
    const sameOrigin = isSameOriginRequest(input);
    const isMutating = MUTATING_METHODS.has(method);
    const baseHeaders = init.headers ?? (isRequestObj ? input.headers : undefined);
    const signal = init.signal ?? (isRequestObj ? input.signal : undefined);

    const requestInit: RequestInit = {
        ...init,
        credentials: init.credentials ?? 'same-origin',
        ...(sameOrigin && isMutating
            ? { headers: withFreshCsrfHeaders(baseHeaders, false) }
            : {}),
    };

    const response = await doFetch(input, requestInit);
    if (!sameOrigin || !isCsrfMismatchResponse(response)) {
        return response;
    }

    if (signal?.aborted) {
        return response;
    }

    const shouldRetry =
        options.retryOnCsrfMismatch !== false &&
        isReplayableRequest(input, init.body);

    if (shouldRetry) {
        const refreshed = await awaitWithAbort(
            refreshCsrfToken({
                pingUrl: options.pingUrl,
                cpPrefix: options.cpPrefix,
                fetchImpl: options.fetchImpl,
            }),
            signal,
        );

        if (signal?.aborted) {
            return response;
        }

        if (refreshed) {
            const retryInit: RequestInit = {
                ...requestInit,
                headers: withFreshCsrfHeaders(requestInit.headers, true),
            };
            const retryResponse = await doFetch(input, retryInit);
            if (
                !signal?.aborted &&
                (isCsrfMismatchResponse(retryResponse) || retryResponse.status === 401) &&
                options.notifyOnFailure !== false
            ) {
                notifyCsrfMismatchToast({ refreshed: false });
            }
            return retryResponse;
        }
    }

    if (!signal?.aborted && options.notifyOnFailure !== false) {
        notifyCsrfMismatchToast({ refreshed: false });
    }
    return response;
}

export interface InertiaHttpExceptionLikeEvent {
    detail: {
        response?: {
            status?: number;
            headers?: Record<string, string | undefined> | Headers;
        };
    };
    preventDefault: () => void;
}

/**
 * Centralized handler for Inertia `router.on('httpException', ...)` events.
 *
 * Detects `403` + `X-CSRF-Error: token-mismatch`, suppresses Inertia's raw iframe error modal
 * via `event.preventDefault()`, refreshes the `XSRF-TOKEN` cookie in the background, and displays
 * a non-destructive Sonner toast without clearing unsaved editor state.
 */
export function handleInertiaCsrfHttpException(
    event: InertiaHttpExceptionLikeEvent,
    options: RefreshCsrfOptions & { onReload?: () => void } = {},
): boolean {
    if (!isCsrfMismatchHttpException(event.detail?.response)) {
        return false;
    }
    event.preventDefault();
    void refreshCsrfToken(options).then((refreshed) => {
        notifyCsrfMismatchToast({ refreshed, onReload: options.onReload });
    });
    return true;
}

/** Resets in-flight CSRF refresh deduplication state between Vitest runs. */
export function resetCsrfRefreshForTests(): void {
    inFlightRefreshes.clear();
}
