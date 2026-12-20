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
