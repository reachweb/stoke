import * as React from 'react';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { getErrorMessageAtPath } from '@/components/fields/BlueprintForm';
import {
    LivePreviewPane,
    type PreviewSessionState,
} from '@/components/studio/LivePreviewPane';
import { TooltipProvider } from '@/components/ui/tooltip';
import {
    CSRF_TOAST_ID,
    cpFetch,
    handleInertiaCsrfHttpException,
    isCsrfMismatchHttpException,
    isCsrfMismatchResponse,
    refreshCsrfToken,
    resetCsrfRefreshForTests,
} from '@/lib/csrf';
import { precognitiveValidate } from '@/lib/precognition';
import SetupPage from '@/pages/Auth/Setup';
import EntriesEdit from '@/pages/Entries/Edit';
import type { EntryEditorPayload } from '@/types/blueprint';
import type { SharedPageProps } from '@/types/inertia';

const mockToastWarning = vi.fn();
const mockToastSuccess = vi.fn();
const mockToastError = vi.fn();

const sharedProps: SharedPageProps = {
    brand: { name: 'Stoke', accentHex: '#1B1B1F', cpPrefix: '/cp', version: '0.1.0' },
    auth: {
        user: {
            id: 1,
            name: 'Theo Brennan',
            email: 'theo@fieldnotes.dev',
            initials: 'TB',
            isSuperAdmin: true,
            roles: ['admin'],
            primaryRole: 'Admin',
            permissions: ['*'],
        },
    },
    nav: {
        collections: [{ handle: 'articles', title: 'Articles', entryCount: 3 }],
        taxonomies: [{ handle: 'tags', title: 'Tags', termCount: 3 }],
        globals: [],
        navigationsCount: 1,
        assetsCount: 0,
        git: { enabled: false, branch: '', ahead: 0, syncedLabel: '' },
    },
    sites: [
        {
            handle: 'default',
            name: 'Fieldnotes Journal',
            locale: 'en',
            urlPrefix: '/',
            domain: 'fieldnotes.dev',
            monogram: 'FJ',
            isDefault: true,
        },
    ],
    activeSite: {
        handle: 'default',
        name: 'Fieldnotes Journal',
        locale: 'en',
        urlPrefix: '/',
        domain: 'fieldnotes.dev',
        monogram: 'FJ',
        isDefault: true,
    },
    flash: {},
    aiPendingCount: 0,
    errors: {},
};

vi.mock('sonner', () => ({
    toast: Object.assign(vi.fn(), {
        success: (...args: unknown[]) => mockToastSuccess(...args),
        error: (...args: unknown[]) => mockToastError(...args),
        warning: (...args: unknown[]) => mockToastWarning(...args),
    }),
}));

vi.mock('@inertiajs/react', () => ({
    Head: ({ title }: { title?: string }) => <title>{title}</title>,
    Link: ({
        href,
        children,
        ...rest
    }: {
        href: string;
        children: React.ReactNode;
        [key: string]: unknown;
    }) => (
        <a href={href} {...rest}>
            {children}
        </a>
    ),
    usePage: () => ({ props: sharedProps, url: '/cp/setup' }),
    useForm: <T extends Record<string, string>>(initial: T) => {
        const [data, setDataState] = React.useState<T>(initial);
        const [errors, setErrorsState] = React.useState<Partial<Record<keyof T, string>>>({});
        return {
            data,
            setData: (key: keyof T, val: string) =>
                setDataState((prev) => ({ ...prev, [key]: val })),
            post: vi.fn(),
            processing: false,
            errors,
            setError: (key: keyof T, message: string) =>
                setErrorsState((prev) => ({ ...prev, [key]: message })),
            clearErrors: (...keys: Array<keyof T>) =>
                setErrorsState((prev) => {
                    if (keys.length === 0) return {};
                    const next = { ...prev };
                    for (const k of keys) {
                        delete next[k];
                    }
                    return next;
                }),
        };
    },
    router: {
        on: () => () => {},
        get: vi.fn(),
        post: vi.fn(),
        put: vi.fn(),
        delete: vi.fn(),
        visit: vi.fn(),
        reload: vi.fn(),
    },
}));

function makePreviewSession(overrides: Partial<PreviewSessionState> = {}): PreviewSessionState {
    return {
        token: '01JPREVTOKEN00000000000099',
        previewUrl: '/cp/preview/01JPREVTOKEN00000000000099',
        channel: 'cp.preview.01JPREVTOKEN00000000000099',
        collection: 'articles',
        entryId: '01JENTRY000000000000000001',
        site: 'default',
        uri: '/articles/hello-stoke',
        version: 1,
        lastGoodVersion: 1,
        renderUs: 900,
        hasErrors: false,
        hasRenderError: false,
        hasLastGoodHtml: true,
        layoutSignature: 'sig-v1',
        warnings: [],
        renderError: null,
        isUnsavedOverlay: true,
        updatedAt: '2026-12-20T12:00:00Z',
        lastGoodAt: '2026-12-20T12:00:00Z',
        ...overrides,
    };
}

function makeCreateEntryPayload(): EntryEditorPayload {
    return {
        mode: 'create',
        collection: {
            handle: 'articles',
            title: 'Articles',
            singularTitle: 'Article',
            route: '/blog/{year}/{slug}',
            dated: true,
            structured: false,
            sortDir: 'desc',
            contentDir: 'content/collections/articles/',
            indexUrl: '/cp/collections/articles',
            createUrl: '/cp/collections/articles/create',
            bulkUrl: '/cp/collections/articles/bulk',
            blueprints: [{ key: 'collections/articles/article', handle: 'article', title: 'Article' }],
            sites: [
                {
                    handle: 'default',
                    name: 'Fieldnotes Journal',
                    locale: 'en',
                    code: 'EN',
                },
            ],
            permissions: {
                canCreate: true,
                canEdit: true,
                canPublish: true,
                canDelete: true,
            },
        },
        blueprint: {
            key: 'collections/articles/article',
            handle: 'article',
            namespace: 'collections/articles',
            title: 'Article',
            sections: [
                {
                    key: 'main',
                    display: 'Content',
                    placement: 'main',
                    fields: [
                        {
                            handle: 'title',
                            display: 'Title',
                            type: 'text',
                            required: true,
                            localizable: true,
                            width: 100,
                        },
                    ],
                },
            ],
        },
        jsonSchema: {
            $schema: 'https://json-schema.org/draft/2020-12/schema',
            type: 'object',
            properties: {
                title: { type: 'string', minLength: 1 },
            },
            required: ['title'],
        },
        entry: {
            id: null,
            collection: 'articles',
            blueprint: 'collections/articles/article',
            site: 'default',
            originId: null,
            slug: '',
            uri: null,
            status: 'draft',
            publishedAt: null,
            updatedAt: null,
            updatedBy: null,
            sourcePath: '',
            etag: null,
            data: { title: '' },
            bodyMarkdown: '',
            backlinks: [],
        },
        locales: [],
        hydratedRelations: { entries: {}, terms: {}, assets: {} },
        colorPresets: [],
        submitUrl: '/cp/collections/articles',
        deleteUrl: null,
    };
}

beforeEach(() => {
    document.cookie = 'XSRF-TOKEN=initial-stale-token; path=/';
    mockToastWarning.mockClear();
    mockToastSuccess.mockClear();
    mockToastError.mockClear();
    resetCsrfRefreshForTests();
});

afterEach(() => {
    document.cookie = 'XSRF-TOKEN=; expires=Thu, 01 Jan 1970 00:00:00 GMT; path=/';
    vi.restoreAllMocks();
    resetCsrfRefreshForTests();
});

describe('Wave 5 — Centralized X-CSRF-Error: token-mismatch Recovery', () => {
    it('detects 403 + X-CSRF-Error: token-mismatch and distinguishes ordinary 403s', () => {
        const csrf403 = new Response('Forbidden', {
            status: 403,
            headers: { 'X-CSRF-Error': 'token-mismatch' },
        });
        const rbac403 = new Response('Forbidden', { status: 403 });

        expect(isCsrfMismatchResponse(csrf403)).toBe(true);
        expect(isCsrfMismatchResponse(rbac403)).toBe(false);

        expect(
            isCsrfMismatchHttpException({
                status: 403,
                headers: { 'X-CSRF-Error': 'token-mismatch' },
            }),
        ).toBe(true);
        expect(
            isCsrfMismatchHttpException({
                status: 403,
                headers: {},
            }),
        ).toBe(false);
    });

    it('cpFetch transparently refreshes XSRF-TOKEN via GET /cp/csrf and retries once with fresh headers', async () => {
        const fetchSpy = vi
            .fn<typeof fetch>()
            // 1. Initial PUT fails with 403 + X-CSRF-Error: token-mismatch
            .mockResolvedValueOnce(
                new Response(JSON.stringify({ message: 'CSRF token mismatch.' }), {
                    status: 403,
                    headers: {
                        'Content-Type': 'application/json',
                        'X-CSRF-Error': 'token-mismatch',
                    },
                }),
            )
            // 2. Refresh ping GET /cp/csrf succeeds and rotates cookie
            .mockImplementationOnce(async () => {
                document.cookie = 'XSRF-TOKEN=rotated-fresh-token; path=/';
                return new Response(null, { status: 204 });
            })
            // 3. Retry PUT succeeds with rotated token
            .mockResolvedValueOnce(
                new Response(JSON.stringify({ ok: true }), {
                    status: 200,
                    headers: { 'Content-Type': 'application/json' },
                }),
            );

        const res = await cpFetch(
            '/cp/settings',
            {
                method: 'PUT',
                headers: {
                    'Content-Type': 'application/json',
                    'X-XSRF-TOKEN': 'initial-stale-token',
                },
                body: JSON.stringify({ brandName: 'Stoke' }),
            },
            { fetchImpl: fetchSpy, cpPrefix: '/cp' },
        );

        expect(res.status).toBe(200);
        expect(fetchSpy).toHaveBeenCalledTimes(3);
        expect(fetchSpy.mock.calls[1]![0]).toBe('/cp/csrf');
        expect(fetchSpy.mock.calls[1]![1]?.method).toBe('GET');
        expect(fetchSpy.mock.calls[2]![1]?.headers).toMatchObject({
            'X-XSRF-TOKEN': 'rotated-fresh-token',
        });
        expect(mockToastWarning).not.toHaveBeenCalled();
    });

    it('cpFetch fires deduplicated Sonner warning toast when CSRF mismatch persists after retry', async () => {
        const fetchSpy = vi
            .fn<typeof fetch>()
            .mockResolvedValueOnce(
                new Response('', { status: 403, headers: { 'X-CSRF-Error': 'token-mismatch' } }),
            )
            .mockResolvedValueOnce(new Response(null, { status: 204 }))
            .mockResolvedValueOnce(
                new Response('', { status: 403, headers: { 'X-CSRF-Error': 'token-mismatch' } }),
            );

        const res = await cpFetch(
            '/cp/settings',
            { method: 'PUT', body: JSON.stringify({ brandName: 'Stoke' }) },
            { fetchImpl: fetchSpy, cpPrefix: '/cp' },
        );

        expect(res.status).toBe(403);
        expect(mockToastWarning).toHaveBeenCalledTimes(1);
        expect(mockToastWarning.mock.calls[0]![1]).toMatchObject({
            id: CSRF_TOAST_ID,
            action: { label: 'Reload' },
        });
    });

    it('cpFetch does NOT retry or show CSRF toast on standard RBAC 403 responses', async () => {
        const fetchSpy = vi
            .fn<typeof fetch>()
            .mockResolvedValueOnce(new Response(JSON.stringify({ error: 'forbidden' }), { status: 403 }));

        const res = await cpFetch(
            '/cp/settings',
            { method: 'PUT', body: JSON.stringify({}) },
            { fetchImpl: fetchSpy, cpPrefix: '/cp' },
        );

        expect(res.status).toBe(403);
        expect(fetchSpy).toHaveBeenCalledTimes(1);
        expect(mockToastWarning).not.toHaveBeenCalled();
    });

    it('cpFetch refuses to attach CSRF headers or retry on cross-origin URLs', async () => {
        const fetchSpy = vi.fn<typeof fetch>().mockResolvedValueOnce(
            new Response('Forbidden', {
                status: 403,
                headers: { 'X-CSRF-Error': 'token-mismatch' },
            }),
        );

        const res = await cpFetch(
            'https://evil.example/steal',
            { method: 'POST', body: JSON.stringify({ test: true }) },
            { fetchImpl: fetchSpy, cpPrefix: '/cp' },
        );

        expect(res.status).toBe(403);
        expect(fetchSpy).toHaveBeenCalledTimes(1);
        const sentHeaders = fetchSpy.mock.calls[0]![1]?.headers as Record<string, string> | undefined;
        expect(sentHeaders?.['X-XSRF-TOKEN']).toBeUndefined();
        expect(sentHeaders?.['X-CSRF-TOKEN']).toBeUndefined();
        expect(mockToastWarning).not.toHaveBeenCalled();
    });

    it('concurrent cpFetch calls deduplicate GET /cp/csrf into a single refresh request', async () => {
        let resolveRefresh!: (resp: Response) => void;
        let refreshCalls = 0;
        const mutatingAttempts = new Map<string, number>();

        vi.spyOn(globalThis, 'fetch').mockImplementation((input, init) => {
            const url = String(input);
            if (url === '/cp/csrf') {
                refreshCalls += 1;
                return new Promise<Response>((resolve) => {
                    resolveRefresh = resolve;
                });
            }
            const attempt = (mutatingAttempts.get(url) ?? 0) + 1;
            mutatingAttempts.set(url, attempt);
            if (attempt === 1) {
                return Promise.resolve(
                    new Response('CSRF mismatch', {
                        status: 403,
                        headers: { 'X-CSRF-Error': 'token-mismatch' },
                    }),
                );
            }
            const headers = init?.headers as Record<string, string> | undefined;
            expect(headers?.['X-XSRF-TOKEN']).toBe('deduped-fresh-token');
            return Promise.resolve(new Response(JSON.stringify({ ok: true }), { status: 200 }));
        });

        const p1 = cpFetch('/cp/settings', { method: 'PUT', body: '{}' }, { cpPrefix: '/cp' });
        const p2 = cpFetch('/cp/entries/1/autosave', { method: 'PUT', body: '{}' }, { cpPrefix: '/cp' });

        await waitFor(() => {
            expect(refreshCalls).toBe(1);
        });

        document.cookie = 'XSRF-TOKEN=deduped-fresh-token; path=/';
        resolveRefresh(new Response(null, { status: 204 }));

        const [r1, r2] = await Promise.all([p1, p2]);
        expect(r1.status).toBe(200);
        expect(r2.status).toBe(200);
        expect(refreshCalls).toBe(1);
    });

    it('handleInertiaCsrfHttpException prevents default modal, refreshes CSRF, and notifies via Sonner', async () => {
        const fetchSpy = vi.fn<typeof fetch>().mockResolvedValueOnce(new Response(null, { status: 204 }));
        const preventDefault = vi.fn();

        const handled = handleInertiaCsrfHttpException(
            {
                detail: {
                    response: {
                        status: 403,
                        headers: { 'x-csrf-error': 'token-mismatch' },
                    },
                },
                preventDefault,
            },
            { fetchImpl: fetchSpy, cpPrefix: '/cp' },
        );

        expect(handled).toBe(true);
        expect(preventDefault).toHaveBeenCalledTimes(1);

        await waitFor(() => {
            expect(fetchSpy).toHaveBeenCalledWith(
                '/cp/csrf',
                expect.objectContaining({ method: 'GET', credentials: 'same-origin' }),
            );
            expect(mockToastWarning).toHaveBeenCalledWith(
                'Security token refreshed.',
                expect.objectContaining({ id: CSRF_TOAST_ID }),
            );
        });

        // Ordinary 500 or non-CSRF 403 is ignored.
        const ignoredPrevent = vi.fn();
        expect(
            handleInertiaCsrfHttpException({
                detail: { response: { status: 500, headers: {} } },
                preventDefault: ignoredPrevent,
            }),
        ).toBe(false);
        expect(ignoredPrevent).not.toHaveBeenCalled();
    });

    it('deduplicates concurrent default refreshCsrfToken calls into one GET ping', async () => {
        let resolvePing!: (res: Response) => void;
        const fetchSpy = vi.spyOn(globalThis, 'fetch').mockImplementation(
            () =>
                new Promise<Response>((resolve) => {
                    resolvePing = resolve;
                }),
        );

        const p1 = refreshCsrfToken();
        const p2 = refreshCsrfToken();
        expect(fetchSpy).toHaveBeenCalledTimes(1);

        resolvePing(new Response(null, { status: 204 }));
        expect(await Promise.all([p1, p2])).toEqual([true, true]);
    });
});

describe('Wave 5 — LivePreviewPane CSRF vs Preview-Token Expiry Distinction', () => {
    it('distinguishes persistent X-CSRF-Error: token-mismatch from preview-token 403 expiry', async () => {
        const csrfFetch = vi
            .fn<typeof fetch>()
            // 1. Initial session boot succeeds
            .mockResolvedValueOnce(
                new Response(JSON.stringify(makePreviewSession()), {
                    status: 200,
                    headers: { 'Content-Type': 'application/json' },
                }),
            )
            // 2. Refresh button push hits 403 X-CSRF-Error: token-mismatch
            .mockResolvedValueOnce(
                new Response('', { status: 403, headers: { 'X-CSRF-Error': 'token-mismatch' } }),
            )
            // 3. CSRF ping GET /cp/csrf
            .mockResolvedValueOnce(new Response(null, { status: 204 }))
            // 4. Retry push still returns 403 X-CSRF-Error: token-mismatch (expired session)
            .mockResolvedValueOnce(
                new Response('', { status: 403, headers: { 'X-CSRF-Error': 'token-mismatch' } }),
            )
            // Unmount DELETE cleanup
            .mockResolvedValue(new Response(null, { status: 204 }));

        const { unmount } = render(
            <TooltipProvider>
                <LivePreviewPane
                    cpPrefix="/cp"
                    collection="articles"
                    entryId="01JENTRY000000000000000001"
                    site="default"
                    blueprint="collections/articles/article"
                    slug="hello-stoke"
                    status="draft"
                    publishedAt={null}
                    originId={null}
                    data={{ title: 'Hello Stoke' }}
                    bodyMarkdown=""
                    isDirty={false}
                    fallbackUri="/articles/hello-stoke"
                    fetchImpl={csrfFetch}
                    pollIntervalMs={0}
                />
            </TooltipProvider>,
        );

        const refreshBtn = await screen.findByRole('button', { name: /refresh preview/i });
        await waitFor(() => expect(refreshBtn).not.toBeDisabled());
        fireEvent.click(refreshBtn);

        await waitFor(() => {
            expect(
                screen.getByText(/session security token expired/i),
            ).toBeInTheDocument();
        });
        expect(screen.queryByText(/preview session expired/i)).not.toBeInTheDocument();
        expect(mockToastWarning).toHaveBeenCalledTimes(1);

        unmount();

        // Plain 403 without X-CSRF-Error still reports preview-token expiry.
        const preview403Fetch = vi
            .fn<typeof fetch>()
            .mockResolvedValueOnce(
                new Response(JSON.stringify(makePreviewSession()), {
                    status: 200,
                    headers: { 'Content-Type': 'application/json' },
                }),
            )
            .mockResolvedValueOnce(new Response('Forbidden', { status: 403 }))
            .mockResolvedValue(new Response(null, { status: 204 }));

        render(
            <TooltipProvider>
                <LivePreviewPane
                    cpPrefix="/cp"
                    collection="articles"
                    entryId="01JENTRY000000000000000001"
                    site="default"
                    blueprint="collections/articles/article"
                    slug="hello-stoke"
                    status="draft"
                    publishedAt={null}
                    originId={null}
                    data={{ title: 'Hello Stoke' }}
                    bodyMarkdown=""
                    isDirty={false}
                    fallbackUri="/articles/hello-stoke"
                    fetchImpl={preview403Fetch}
                    pollIntervalMs={0}
                />
            </TooltipProvider>,
        );

        const refreshBtn2 = await screen.findByRole('button', { name: /refresh preview/i });
        await waitFor(() => expect(refreshBtn2).not.toBeDisabled());
        fireEvent.click(refreshBtn2);

        await waitFor(() => {
            expect(
                screen.getByText(/preview session expired\. try again to start a new preview\./i),
            ).toBeInTheDocument();
        });
    });
});

describe('Wave 5 — Client Precognition Blur Validation (Auth/Setup & Entries/Edit)', () => {
    it('precognitiveValidate sends Precognition headers and normalizes 422 / 204 responses', async () => {
        const fetchSpy = vi
            .fn<typeof fetch>()
            .mockResolvedValueOnce(
                new Response(
                    JSON.stringify({
                        message: 'Validation failed.',
                        errors: { slug: ['Slug "hello" is already used.'] },
                    }),
                    { status: 422, headers: { 'Content-Type': 'application/json', Precognition: 'true' } },
                ),
            )
            .mockResolvedValueOnce(
                new Response(null, {
                    status: 204,
                    headers: { Precognition: 'true', 'Precognition-Success': 'true' },
                }),
            );

        const errRes = await precognitiveValidate({
            url: '/cp/collections/articles',
            method: 'POST',
            payload: { slug: 'hello' },
            validateOnly: ['slug'],
            fetchImpl: fetchSpy,
        });
        expect(errRes).toEqual({
            ok: false,
            status: 422,
            errors: { slug: 'Slug "hello" is already used.' },
        });
        expect(fetchSpy.mock.calls[0]![1]?.headers).toMatchObject({
            Precognition: 'true',
            'Precognition-Validate-Only': 'slug',
        });

        const okRes = await precognitiveValidate({
            url: '/cp/collections/articles',
            method: 'POST',
            payload: { slug: 'fresh-slug' },
            validateOnly: ['slug'],
            fetchImpl: fetchSpy,
        });
        expect(okRes).toEqual({ ok: true, status: 204, errors: {} });
    });

    it('Auth/Setup validates email on blur via Precognition and renders directly in existing error slot', async () => {
        const fetchSpy = vi
            .spyOn(globalThis, 'fetch')
            .mockResolvedValueOnce(
                new Response(
                    JSON.stringify({
                        message: 'The email field must be a valid email address.',
                        errors: { email: ['The email field must be a valid email address.'] },
                    }),
                    { status: 422, headers: { 'Content-Type': 'application/json' } },
                ),
            )
            .mockResolvedValueOnce(
                new Response(null, {
                    status: 204,
                    headers: { Precognition: 'true', 'Precognition-Success': 'true' },
                }),
            );

        render(<SetupPage />);

        const passwordInput = document.getElementById('setup-password') as HTMLInputElement;
        fireEvent.change(passwordInput, { target: { value: 'super-secret-password-99!' } });

        const emailInput = screen.getByLabelText(/^email$/i);
        fireEvent.change(emailInput, { target: { value: 'bad-email' } });
        fireEvent.blur(emailInput);

        await waitFor(() => {
            expect(
                screen.getByText(/must be a valid email address/i),
            ).toBeInTheDocument();
        });
        expect(fetchSpy).toHaveBeenCalledWith(
            '/cp/setup',
            expect.objectContaining({
                method: 'POST',
                headers: expect.objectContaining({
                    Precognition: 'true',
                    'Precognition-Validate-Only': 'email',
                }),
            }),
        );
        const sentSetupBody = JSON.parse(String(fetchSpy.mock.calls[0]![1]?.body)) as Record<
            string,
            unknown
        >;
        expect(sentSetupBody).toEqual({ email: 'bad-email' });
        expect(sentSetupBody).not.toHaveProperty('password');
        expect(sentSetupBody).not.toHaveProperty('password_confirmation');

        // Emptying email clears any stale Precognition error cleanly.
        fireEvent.change(emailInput, { target: { value: '' } });
        fireEvent.blur(emailInput);
        await waitFor(() => {
            expect(
                screen.queryByText(/must be a valid email address/i),
            ).not.toBeInTheDocument();
        });

        fireEvent.change(emailInput, { target: { value: 'theo@fieldnotes.dev' } });
        fireEvent.blur(emailInput);

        await waitFor(() => {
            expect(
                screen.queryByText(/must be a valid email address/i),
            ).not.toBeInTheDocument();
        });
    });

    it('Entries/Edit validates slug on blur via Precognition and surfaces duplicate_uri collision inline', async () => {
        const fetchSpy = vi
            .spyOn(globalThis, 'fetch')
            .mockResolvedValueOnce(
                new Response(
                    JSON.stringify({
                        message: 'Slug "field-types-every-day" is already used by an entry in Articles.',
                        errors: {
                            slug: [
                                'Slug "field-types-every-day" is already used by an entry in Articles.',
                            ],
                        },
                    }),
                    { status: 422, headers: { 'Content-Type': 'application/json' } },
                ),
            )
            .mockResolvedValueOnce(
                new Response(null, {
                    status: 204,
                    headers: { Precognition: 'true', 'Precognition-Success': 'true' },
                }),
            );

        render(
            <TooltipProvider>
                <EntriesEdit {...makeCreateEntryPayload()} />
            </TooltipProvider>,
        );

        const slugInput = document.getElementById('entry-slug') as HTMLInputElement;
        expect(slugInput).toBeTruthy();
        fireEvent.change(slugInput, { target: { value: 'field-types-every-day' } });
        fireEvent.blur(slugInput);

        await waitFor(() => {
            expect(
                screen.getByText(
                    /Slug "field-types-every-day" is already used by an entry in Articles\./i,
                ),
            ).toBeInTheDocument();
        });
        expect(fetchSpy).toHaveBeenCalledWith(
            '/cp/collections/articles',
            expect.objectContaining({
                method: 'POST',
                headers: expect.objectContaining({
                    Precognition: 'true',
                    'Precognition-Validate-Only': 'slug',
                }),
            }),
        );

        fireEvent.change(slugInput, { target: { value: 'unique-essay-slug' } });
        fireEvent.blur(slugInput);

        await waitFor(() => {
            expect(
                screen.queryByText(/is already used by an entry in Articles/i),
            ).not.toBeInTheDocument();
        });
    });

    it('resolves indexed relation errors inline and isolates concurrent per-field Precognition blurs', async () => {
        // Direct unit check for array-backed RHF relation errors (`data.related.0`).
        expect(
            getErrorMessageAtPath(
                {
                    data: {
                        related: [{ type: 'server', message: 'Referenced entry "ghost" does not exist.' }],
                    },
                },
                'data.related',
            ),
        ).toBe('Referenced entry "ghost" does not exist.');

        let resolveSlug!: (resp: Response) => void;
        let resolveCode!: (resp: Response) => void;
        let slugAborted = false;

        vi.spyOn(globalThis, 'fetch').mockImplementation((_input, init) => {
            const headers = init?.headers as Record<string, string> | undefined;
            const validateOnly = headers?.['Precognition-Validate-Only'];
            if (validateOnly === 'slug') {
                init?.signal?.addEventListener('abort', () => {
                    slugAborted = true;
                });
                return new Promise<Response>((resolve) => {
                    resolveSlug = resolve;
                });
            }
            if (validateOnly === 'data.code') {
                return new Promise<Response>((resolve) => {
                    resolveCode = resolve;
                });
            }
            return Promise.resolve(
                new Response(null, { status: 204, headers: { 'Precognition-Success': 'true' } }),
            );
        });

        const payload = makeCreateEntryPayload();
        payload.blueprint.sections[0]!.fields.push({
            handle: 'code',
            display: 'Reference Code',
            type: 'text',
            required: false,
            localizable: true,
            width: 100,
            validate: [{ rule: 'unique_in_collection' }],
        });
        payload.entry.data = { title: 'Hello', code: 'DUP-01' };

        render(
            <TooltipProvider>
                <EntriesEdit {...payload} />
            </TooltipProvider>,
        );

        const slugInput = document.getElementById('entry-slug') as HTMLInputElement;
        const codeInput = screen.getByLabelText(/reference code/i);

        fireEvent.change(slugInput, { target: { value: 'colliding-slug' } });
        fireEvent.blur(slugInput);
        fireEvent.blur(codeInput);

        await waitFor(() => {
            expect(resolveSlug).toBeTypeOf('function');
            expect(resolveCode).toBeTypeOf('function');
        });
        expect(slugAborted).toBe(false);

        resolveSlug(
            new Response(
                JSON.stringify({
                    message: 'Slug collision',
                    errors: { slug: ['Slug "colliding-slug" is already used.'] },
                }),
                { status: 422, headers: { 'Content-Type': 'application/json' } },
            ),
        );
        resolveCode(
            new Response(
                JSON.stringify({
                    message: 'Code collision',
                    errors: { 'data.code': ['Reference code "DUP-01" is already in use.'] },
                }),
                { status: 422, headers: { 'Content-Type': 'application/json' } },
            ),
        );

        await waitFor(() => {
            expect(screen.getByText(/Slug "colliding-slug" is already used\./i)).toBeInTheDocument();
            expect(
                screen.getByText(/Reference code "DUP-01" is already in use\./i),
            ).toBeInTheDocument();
        });
    });
});
