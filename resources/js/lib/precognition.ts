import { buildJsonHeaders, cpFetch } from '@/lib/csrf';

export interface PrecognitionValidationOptions {
    url: string;
    method?: 'POST' | 'PUT' | 'PATCH';
    payload: Record<string, unknown>;
    validateOnly?: string[];
    signal?: AbortSignal;
    fetchImpl?: typeof fetch;
    cpPrefix?: string;
}

export interface PrecognitionValidationResult {
    ok: boolean;
    status: number;
    errors: Record<string, string>;
}

/**
 * Extracts a flat `Record<string, string>` error map from a Laravel `422` validation response
 * (accepting both standard `Record<string, string[]>` and flat `Record<string, string>` bags).
 */
export function normalizeValidationErrors(
    raw: Record<string, unknown> | null | undefined,
): Record<string, string> {
    const out: Record<string, string> = {};
    if (!raw || typeof raw !== 'object') {
        return out;
    }
    for (const [key, value] of Object.entries(raw)) {
        if (Array.isArray(value)) {
            const first = value.find((item) => typeof item === 'string' && item.trim().length > 0);
            if (typeof first === 'string') {
                out[key] = first;
            }
        } else if (typeof value === 'string' && value.trim().length > 0) {
            out[key] = value;
        }
    }
    return out;
}

/**
 * Executes a Laravel Precognition live validation request (`Precognition: true` +
 * optional `Precognition-Validate-Only`) using `cpFetch` so CSRF token rotations recover
 * automatically without losing editor state.
 */
export async function precognitiveValidate(
    options: PrecognitionValidationOptions,
): Promise<PrecognitionValidationResult> {
    const validateOnly = (options.validateOnly ?? [])
        .map((field) => field.trim())
        .filter(Boolean);

    const extraHeaders: Record<string, string> = {
        Precognition: 'true',
    };
    if (validateOnly.length > 0) {
        extraHeaders['Precognition-Validate-Only'] = validateOnly.join(',');
    }

    const res = await cpFetch(
        options.url,
        {
            method: options.method ?? 'POST',
            credentials: 'same-origin',
            headers: buildJsonHeaders(extraHeaders),
            body: JSON.stringify(options.payload),
            signal: options.signal,
        },
        {
            fetchImpl: options.fetchImpl,
            cpPrefix: options.cpPrefix,
        },
    );

    if (res.status === 204 || res.headers.get('precognition-success') === 'true') {
        return { ok: true, status: res.status, errors: {} };
    }

    if (res.status === 422) {
        const body = (await res.json().catch(() => ({}))) as {
            errors?: Record<string, unknown>;
        };
        return {
            ok: false,
            status: 422,
            errors: normalizeValidationErrors(body.errors),
        };
    }

    return { ok: false, status: res.status, errors: {} };
}
