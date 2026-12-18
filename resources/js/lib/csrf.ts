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
 * Builds standard JSON request headers carrying Laravel CSRF protection headers.
 */
export function buildJsonHeaders(extra: Record<string, string> = {}): Record<string, string> {
    const headers: Record<string, string> = {
        Accept: 'application/json',
        'Content-Type': 'application/json',
        'X-Requested-With': 'XMLHttpRequest',
        ...extra,
    };

    const { xsrfCookie, metaToken } = readCsrfToken();
    if (xsrfCookie) {
        headers['X-XSRF-TOKEN'] = xsrfCookie;
    }
    if (metaToken) {
        headers['X-CSRF-TOKEN'] = metaToken;
    }

    return headers;
}
