import * as React from 'react';
import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { getErrorMessageAtPath } from '@/components/fields/BlueprintForm';
import { TermsRelationField } from '@/components/fields/TermsRelationField';
import { FocalPointDialog } from '@/components/media/FocalPointDialog';
import {
    LivePreviewPane,
    type PreviewSessionState,
} from '@/components/studio/LivePreviewPane';
import { TooltipProvider } from '@/components/ui/tooltip';
import {
    createAssetFolder,
    cropAssetFile,
    deleteAssetByPath,
    fetchAssetsList,
    updateAssetMeta,
    uploadAssetFile,
} from '@/lib/assetApi';
import {
    CSRF_TOAST_ID,
    cpFetch,
    handleInertiaCsrfHttpException,
    isCsrfMismatchHttpException,
    isCsrfMismatchResponse,
    isSameOriginRequest,
    refreshCsrfToken,
    resetCsrfRefreshForTests,
    sanitizeRelativeCpPrefix,
} from '@/lib/csrf';
import { createBroadcastAuthHandler, resolveSafeAuthEndpoint } from '@/lib/echo';
import { precognitiveValidate } from '@/lib/precognition';
import SetupPage from '@/pages/Auth/Setup';
import EntriesEdit from '@/pages/Entries/Edit';
import EntriesIndex from '@/pages/Entries/Index';
import TaxonomiesIndex from '@/pages/Taxonomies/Index';
import type { EntryEditorPayload } from '@/types/blueprint';
import type { SharedPageProps } from '@/types/inertia';
import type { AssetItemDto } from '@/types/media';

const mockToastWarning = vi.fn();
const mockToastSuccess = vi.fn();
const mockToastError = vi.fn();
const mockRouterPost = vi.fn();
const mockRouterPut = vi.fn();
const mockRouterVisit = vi.fn();
const mockFormPost = vi.fn();
const routerBeforeListeners = new Set<
    (event: {
        detail: { visit: { url: URL; method: string; only?: string[] } };
        preventDefault: () => void;
    }) => void
>();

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
            post: (...args: unknown[]) => mockFormPost(...args),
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
        on: (
            event: string,
            cb: (ev: {
                detail: { visit: { url: URL; method: string; only?: string[] } };
                preventDefault: () => void;
            }) => void,
        ) => {
            if (event === 'before') {
                routerBeforeListeners.add(cb);
                return () => {
                    routerBeforeListeners.delete(cb);
                };
            }
            return () => {};
        },
        get: vi.fn(),
        post: (...args: unknown[]) => mockRouterPost(...args),
        put: (...args: unknown[]) => mockRouterPut(...args),
        delete: vi.fn(),
        visit: (...args: unknown[]) => mockRouterVisit(...args),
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
    document.body.querySelectorAll('script[data-page="app"]').forEach((el) => el.remove());
    sharedProps.brand.cpPrefix = '/cp';
    mockToastWarning.mockClear();
    mockToastSuccess.mockClear();
    mockToastError.mockClear();
    mockRouterPost.mockReset();
    mockRouterPut.mockReset();
    mockRouterVisit.mockReset();
    mockFormPost.mockReset();
    routerBeforeListeners.clear();
    resetCsrfRefreshForTests();
});

afterEach(() => {
    document.cookie = 'XSRF-TOKEN=; expires=Thu, 01 Jan 1970 00:00:00 GMT; path=/';
    document.body.querySelectorAll('script[data-page="app"]').forEach((el) => el.remove());
    sharedProps.brand.cpPrefix = '/cp';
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

describe('Slice 5 Review Fixes — CSRF Hardening, LivePreview, Precognition Races, XHR & Custom CP Prefix', () => {
    it('Fix 2: deduplicates concurrent CSRF refreshes when fetchImpl === globalThis.fetch and in createBroadcastAuthHandler', async () => {
        let resolvePing!: (res: Response) => void;
        let pingCalls = 0;
        const attemptMap = new Map<string, number>();

        vi.spyOn(globalThis, 'fetch').mockImplementation((input) => {
            const url = String(input);
            if (url === '/cp/csrf') {
                pingCalls += 1;
                return new Promise<Response>((resolve) => {
                    resolvePing = resolve;
                });
            }
            const attempt = (attemptMap.get(url) ?? 0) + 1;
            attemptMap.set(url, attempt);
            if (attempt === 1) {
                return Promise.resolve(
                    new Response('', {
                        status: 403,
                        headers: { 'X-CSRF-Error': 'token-mismatch' },
                    }),
                );
            }
            if (url === '/broadcasting/auth') {
                return Promise.resolve(
                    new Response(JSON.stringify({ auth: 'stoke:sig' }), {
                        status: 200,
                        headers: { 'Content-Type': 'application/json' },
                    }),
                );
            }
            return Promise.resolve(new Response(JSON.stringify({ ok: true }), { status: 200 }));
        });

        // 1. Direct refreshCsrfToken({ fetchImpl: globalThis.fetch }) still participates in single-flight dedupe.
        const r1 = refreshCsrfToken({ fetchImpl: globalThis.fetch });
        const r2 = refreshCsrfToken();
        expect(pingCalls).toBe(1);
        resolvePing(new Response(null, { status: 204 }));
        expect(await Promise.all([r1, r2])).toEqual([true, true]);

        // 2. Production createBroadcastAuthHandler (no fetchImpl override) deduplicates with concurrent cpFetch.
        pingCalls = 0;
        const authHandler = createBroadcastAuthHandler('/broadcasting/auth');
        const authPromise = new Promise<{ err: Error | null; auth: string | null }>((resolve) => {
            authHandler({ socketId: '1234.5678', channelName: 'private-cp.test' }, (err, data) => {
                resolve({ err, auth: data?.auth ?? null });
            });
        });
        const settingsPromise = cpFetch(
            '/cp/settings',
            { method: 'PUT', body: '{}' },
            { fetchImpl: globalThis.fetch, cpPrefix: '/cp' },
        );

        await waitFor(() => {
            expect(pingCalls).toBe(1);
        });
        resolvePing(new Response(null, { status: 204 }));

        const [authRes, settingsRes] = await Promise.all([authPromise, settingsPromise]);
        expect(authRes).toEqual({ err: null, auth: 'stoke:sig' });
        expect(settingsRes.status).toBe(200);
        expect(pingCalls).toBe(1);
    });

    it('Fix 3: cpFetch suppresses false-positive CSRF toast when aborted before or during CSRF refresh', async () => {
        let resolveRefresh!: (res: Response) => void;
        const fetchSpy = vi
            .fn<typeof fetch>()
            .mockResolvedValueOnce(
                new Response('', { status: 403, headers: { 'X-CSRF-Error': 'token-mismatch' } }),
            )
            .mockImplementationOnce(
                () =>
                    new Promise<Response>((resolve) => {
                        resolveRefresh = resolve;
                    }),
            );

        const controller = new AbortController();
        const reqPromise = cpFetch(
            '/cp/settings',
            { method: 'PUT', body: '{}', signal: controller.signal },
            { fetchImpl: fetchSpy, cpPrefix: '/cp' },
        );

        await waitFor(() => {
            expect(resolveRefresh).toBeTypeOf('function');
        });

        // Abort while GET /cp/csrf is still in flight.
        controller.abort();
        const res = await reqPromise;
        expect(res.status).toBe(403);
        expect(fetchSpy).toHaveBeenCalledTimes(2);
        expect(mockToastWarning).not.toHaveBeenCalled();

        // Also handles `Request.signal` when `init.signal` is omitted.
        const reqController = new AbortController();
        const requestObj = new Request('http://localhost:3000/cp/settings', {
            method: 'POST',
            signal: reqController.signal,
        });
        const fetchSpy2 = vi.fn<typeof fetch>().mockImplementationOnce(async () => {
            reqController.abort();
            return new Response('', {
                status: 403,
                headers: { 'X-CSRF-Error': 'token-mismatch' },
            });
        });

        const res2 = await cpFetch(requestObj, {}, { fetchImpl: fetchSpy2, cpPrefix: '/cp' });
        expect(res2.status).toBe(403);
        expect(fetchSpy2).toHaveBeenCalledTimes(1);
        expect(mockToastWarning).not.toHaveBeenCalled();

        // Resolve lingering promise cleanly.
        resolveRefresh(new Response(null, { status: 204 }));
    });

    it('Fix 7: rejects backslash-prefixed and control-char paths across same-origin guards', () => {
        expect(isSameOriginRequest('/cp/settings')).toBe(true);
        expect(isSameOriginRequest('/\\evil.example/steal')).toBe(false);
        expect(isSameOriginRequest('\\\\evil.example/steal')).toBe(false);
        expect(isSameOriginRequest('//evil.example/steal')).toBe(false);
        expect(isSameOriginRequest('/\t/evil.example/steal')).toBe(false);

        expect(sanitizeRelativeCpPrefix('/admin/')).toBe('/admin');
        expect(sanitizeRelativeCpPrefix('/\\evil.example')).toBe('/cp');
        expect(sanitizeRelativeCpPrefix('\\\\evil.example')).toBe('/cp');
        expect(sanitizeRelativeCpPrefix('/\t/evil.example')).toBe('/cp');

        expect(resolveSafeAuthEndpoint('/admin/broadcasting/auth')).toBe('/admin/broadcasting/auth');
        expect(resolveSafeAuthEndpoint('/\\evil.example/auth')).toBe('/broadcasting/auth');
        expect(resolveSafeAuthEndpoint('\\\\evil.example/auth')).toBe('/broadcasting/auth');
        expect(resolveSafeAuthEndpoint('/\n/evil.example/auth')).toBe('/broadcasting/auth');
    });

    it('Fix 8: refreshCsrfToken rejects redirected 200 OK and non-204 responses', async () => {
        const redirected200 = new Response('<html>Login</html>', { status: 200 });
        Object.defineProperty(redirected200, 'redirected', { value: true });

        const fetchRedirected = vi.fn<typeof fetch>().mockResolvedValueOnce(redirected200);
        expect(await refreshCsrfToken({ fetchImpl: fetchRedirected })).toBe(false);

        const plain200 = new Response('OK', { status: 200 });
        const fetch200 = vi.fn<typeof fetch>().mockResolvedValueOnce(plain200);
        expect(await refreshCsrfToken({ fetchImpl: fetch200 })).toBe(false);

        const redirected204 = new Response(null, { status: 204 });
        Object.defineProperty(redirected204, 'redirected', { value: true });
        const fetchRedirected204 = vi.fn<typeof fetch>().mockResolvedValueOnce(redirected204);
        expect(await refreshCsrfToken({ fetchImpl: fetchRedirected204 })).toBe(false);

        const valid204 = new Response(null, { status: 204 });
        const fetch204 = vi.fn<typeof fetch>().mockResolvedValueOnce(valid204);
        expect(await refreshCsrfToken({ fetchImpl: fetch204 })).toBe(true);
    });

    it('Fix 1 & Fix 11: LivePreviewPane handles 401 session expiry, RBAC 403 messages, and Refresh after token reset', async () => {
        // 1. Push retry returns 401 Unauthorized -> toasts & shows session-expired bootError.
        const push401Fetch = vi
            .fn<typeof fetch>()
            .mockResolvedValueOnce(
                new Response(JSON.stringify(makePreviewSession()), {
                    status: 200,
                    headers: { 'Content-Type': 'application/json' },
                }),
            )
            .mockResolvedValueOnce(
                new Response('', { status: 403, headers: { 'X-CSRF-Error': 'token-mismatch' } }),
            )
            .mockResolvedValueOnce(new Response(null, { status: 204 }))
            .mockResolvedValueOnce(new Response('Unauthorized', { status: 401 }))
            .mockResolvedValue(new Response(null, { status: 204 }));

        const first = render(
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
                    fetchImpl={push401Fetch}
                    pollIntervalMs={0}
                />
            </TooltipProvider>,
        );

        const refreshBtn1 = await screen.findByRole('button', { name: /refresh preview/i });
        await waitFor(() => expect(refreshBtn1).not.toBeDisabled());
        fireEvent.click(refreshBtn1);

        await waitFor(() => {
            expect(
                screen.getByText(/Session expired\. Reload to sign back in and resume live preview\./i),
            ).toBeInTheDocument();
        });
        expect(mockToastWarning).toHaveBeenCalledTimes(1);
        first.unmount();

        // 2. Initial session boot returns 401 -> toasts & shows session-expired bootError.
        mockToastWarning.mockClear();
        const boot401Fetch = vi
            .fn<typeof fetch>()
            .mockResolvedValueOnce(new Response('Unauthorized', { status: 401 }));

        const second = render(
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
                    fetchImpl={boot401Fetch}
                    pollIntervalMs={0}
                />
            </TooltipProvider>,
        );

        await waitFor(() => {
            expect(
                screen.getByText(/Session expired\. Reload to sign back in and resume live preview\./i),
            ).toBeInTheDocument();
        });
        expect(mockToastWarning).toHaveBeenCalledTimes(1);
        second.unmount();

        // 3. Non-CSRF 403 surfaces server RBAC message and toolbar Refresh restarts a new session.
        let sessionBootCount = 0;
        const rbac403Fetch = vi.fn<typeof fetch>(async (input, init) => {
            const url = String(input);
            if (url === '/cp/preview/session' && init?.method === 'POST') {
                sessionBootCount += 1;
                return new Response(
                    JSON.stringify(
                        makePreviewSession({
                            token: `01JPREVTOKEN0000000000000${sessionBootCount}`,
                            previewUrl: `/cp/preview/01JPREVTOKEN0000000000000${sessionBootCount}`,
                        }),
                    ),
                    { status: 200, headers: { 'Content-Type': 'application/json' } },
                );
            }
            if (init?.method === 'POST') {
                return new Response(
                    JSON.stringify({
                        error: 'forbidden',
                        message: 'You do not have permission to preview entries in Articles.',
                    }),
                    { status: 403, headers: { 'Content-Type': 'application/json' } },
                );
            }
            return new Response(null, { status: 204 });
        });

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
                    fetchImpl={rbac403Fetch}
                    pollIntervalMs={0}
                />
            </TooltipProvider>,
        );

        const refreshBtn3 = await screen.findByRole('button', { name: /refresh preview/i });
        await waitFor(() => expect(refreshBtn3).not.toBeDisabled());
        expect(sessionBootCount).toBe(1);

        fireEvent.click(refreshBtn3);
        await waitFor(() => {
            expect(
                screen.getByText(/You do not have permission to preview entries in Articles\./i),
            ).toBeInTheDocument();
        });
        expect(screen.queryByText(/preview session expired/i)).not.toBeInTheDocument();

        // Clicking toolbar Refresh when `sessionTokenRef.current` was cleared boots a fresh session.
        fireEvent.click(refreshBtn3);
        await waitFor(() => {
            expect(sessionBootCount).toBe(2);
        });
    });

    it('Fix 5 & Fix 10: prevents Precognition async races, ignores Radix Popover blur, and settles submitEntryValues on intercepted 403', async () => {
        // 1. Auth/Setup: changing email or submitting aborts in-flight Precognition & discards stale 422.
        let resolveSetupEmail!: (resp: Response) => void;
        let setupAborted = false;
        vi.spyOn(globalThis, 'fetch').mockImplementation((_input, init) => {
            init?.signal?.addEventListener('abort', () => {
                setupAborted = true;
            });
            return new Promise<Response>((resolve) => {
                resolveSetupEmail = resolve;
            });
        });

        const setupView = render(<SetupPage />);
        const emailInput = screen.getByLabelText(/^email$/i);
        fireEvent.change(emailInput, { target: { value: 'stale@bad' } });
        fireEvent.blur(emailInput);

        await waitFor(() => expect(resolveSetupEmail).toBeTypeOf('function'));
        fireEvent.change(emailInput, { target: { value: 'fresh@fieldnotes.dev' } });
        expect(setupAborted).toBe(true);

        resolveSetupEmail(
            new Response(
                JSON.stringify({ errors: { email: ['Stale email error should not render'] } }),
                { status: 422, headers: { 'Content-Type': 'application/json' } },
            ),
        );
        await Promise.resolve();
        expect(screen.queryByText(/Stale email error should not render/i)).not.toBeInTheDocument();

        // Submit also aborts any in-flight Precognition controller.
        setupAborted = false;
        fireEvent.blur(emailInput);
        await waitFor(() => expect(resolveSetupEmail).toBeTypeOf('function'));
        const submitBtn = screen.getByRole('button', { name: /create admin and continue/i });
        fireEvent.click(submitBtn);
        expect(setupAborted).toBe(true);
        expect(mockFormPost).toHaveBeenCalledTimes(1);
        setupView.unmount();

        // 2. Entries/Edit: clearing/changing slug aborts & clears error, Radix Popover blur is ignored,
        // and submitEntryValues settles cleanly on intercepted CSRF 403 during Save & Leave.
        let resolveSlugCheck!: (resp: Response) => void;
        let slugCheckAborted = false;
        const editFetchSpy = vi.spyOn(globalThis, 'fetch').mockImplementation((_input, init) => {
            init?.signal?.addEventListener('abort', () => {
                slugCheckAborted = true;
            });
            return new Promise<Response>((resolve) => {
                resolveSlugCheck = resolve;
            });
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
        payload.entry.data = { title: 'Race test', code: 'CODE-1' };

        render(
            <TooltipProvider>
                <EntriesEdit {...payload} />
            </TooltipProvider>,
        );

        const slugInput = document.getElementById('entry-slug') as HTMLInputElement;
        fireEvent.change(slugInput, { target: { value: 'taken-slug' } });
        fireEvent.blur(slugInput);
        await waitFor(() => expect(resolveSlugCheck).toBeTypeOf('function'));

        // Clearing slug aborts in-flight check and discards late 422.
        fireEvent.change(slugInput, { target: { value: '' } });
        expect(slugCheckAborted).toBe(true);
        fireEvent.blur(slugInput);
        resolveSlugCheck(
            new Response(
                JSON.stringify({ errors: { slug: ['Taken slug stale error'] } }),
                { status: 422, headers: { 'Content-Type': 'application/json' } },
            ),
        );
        await Promise.resolve();
        expect(screen.queryByText(/Taken slug stale error/i)).not.toBeInTheDocument();

        // Blur into a Radix Popover or floating overlay must NOT trigger Precognition.
        editFetchSpy.mockClear();
        const popperWrapper = document.createElement('div');
        popperWrapper.setAttribute('data-radix-popper-content-wrapper', '');
        const popperBtn = document.createElement('button');
        popperWrapper.appendChild(popperBtn);
        document.body.appendChild(popperWrapper);

        const codeInput = screen.getByLabelText(/reference code/i);
        fireEvent.blur(codeInput, { relatedTarget: popperBtn });
        expect(editFetchSpy).not.toHaveBeenCalled();
        popperWrapper.remove();

        // Save & Leave must settle cleanly when router.post hits an intercepted 403 (onFinish only).
        fireEvent.change(slugInput, { target: { value: 'valid-save-slug' } });
        mockRouterPost.mockImplementationOnce(
            (
                _url: string,
                _data: unknown,
                options: {
                    onHttpException?: (res: { status?: number }) => boolean | undefined;
                    onFinish?: () => void;
                },
            ) => {
                options.onHttpException?.({ status: 403 });
                options.onFinish?.();
            },
        );

        const preventDefault = vi.fn();
        for (const listener of routerBeforeListeners) {
            listener({
                detail: {
                    visit: {
                        url: new URL('http://localhost:3000/cp/collections/articles'),
                        method: 'get',
                    },
                },
                preventDefault,
            });
        }
        expect(preventDefault).toHaveBeenCalledTimes(1);

        const saveAndLeaveBtn = await screen.findByRole('button', { name: /save and leave/i });
        fireEvent.click(saveAndLeaveBtn);

        await waitFor(() => {
            expect(mockRouterPost).toHaveBeenCalledTimes(1);
            expect(saveAndLeaveBtn).not.toBeDisabled();
        });
        expect(mockRouterVisit).not.toHaveBeenCalled();
    });

    it('Fix 6: uploadAssetFile XHR branch handles 401 after CSRF retry, same-origin guards, onabort, and ontimeout', async () => {
        const OriginalXhr = globalThis.XMLHttpRequest;
        interface MockXhrRecord {
            url: string;
            withCredentials: boolean;
            headers: Record<string, string>;
        }
        const recorded: MockXhrRecord[] = [];
        let scriptQueue: Array<(xhr: MockXhrInstance) => void> = [];

        class MockXhrInstance {
            status = 0;
            responseText = '';
            withCredentials = false;
            upload = { onprogress: null as ((ev: ProgressEvent) => void) | null };
            onload: (() => void) | null = null;
            onerror: (() => void) | null = null;
            onabort: (() => void) | null = null;
            ontimeout: (() => void) | null = null;
            private responseHeaders = new Map<string, string>();
            private record: MockXhrRecord = { url: '', withCredentials: false, headers: {} };

            open(_method: string, url: string) {
                this.record.url = url;
            }
            setRequestHeader(name: string, value: string) {
                this.record.headers[name] = value;
            }
            getResponseHeader(name: string) {
                return this.responseHeaders.get(name.toLowerCase()) ?? null;
            }
            setMockResponse(status: number, body: string, headers: Record<string, string> = {}) {
                this.status = status;
                this.responseText = body;
                for (const [k, v] of Object.entries(headers)) {
                    this.responseHeaders.set(k.toLowerCase(), v);
                }
            }
            send() {
                this.record.withCredentials = this.withCredentials;
                recorded.push({ ...this.record, headers: { ...this.record.headers } });
                const step = scriptQueue.shift();
                queueMicrotask(() => step?.(this));
            }
        }

        globalThis.XMLHttpRequest = MockXhrInstance as unknown as typeof XMLHttpRequest;
        try {
            vi.spyOn(globalThis, 'fetch').mockResolvedValue(new Response(null, { status: 204 }));
            const file = new File(['hello'], 'hero.png', { type: 'image/png' });

            // 1. Same-origin XHR: 403 CSRF mismatch -> refresh 204 -> retry 401 fires toast.
            scriptQueue = [
                (xhr) => {
                    xhr.setMockResponse(403, JSON.stringify({ message: 'CSRF mismatch' }), {
                        'X-CSRF-Error': 'token-mismatch',
                    });
                    xhr.onload?.();
                },
                (xhr) => {
                    xhr.setMockResponse(401, JSON.stringify({ message: 'Unauthenticated.' }));
                    xhr.onload?.();
                },
            ];

            await expect(
                uploadAssetFile({
                    file,
                    uploadUrl: '/cp/assets/upload',
                    onProgress: vi.fn(),
                    useFetch: false,
                }),
            ).rejects.toThrow(/Unauthenticated/i);

            expect(recorded[0]!.withCredentials).toBe(true);
            expect(recorded[0]!.headers['X-XSRF-TOKEN']).toBe('initial-stale-token');
            expect(mockToastWarning).toHaveBeenCalledTimes(1);

            // 2. Cross-origin XHR: omits withCredentials and CSRF headers completely.
            recorded.length = 0;
            mockToastWarning.mockClear();
            scriptQueue = [
                (xhr) => {
                    xhr.setMockResponse(403, JSON.stringify({ message: 'Forbidden' }), {
                        'X-CSRF-Error': 'token-mismatch',
                    });
                    xhr.onload?.();
                },
            ];
            await expect(
                uploadAssetFile({
                    file,
                    uploadUrl: 'https://cdn.evil.example/upload',
                    onProgress: vi.fn(),
                    useFetch: false,
                }),
            ).rejects.toThrow(/Forbidden/i);
            expect(recorded[0]!.withCredentials).toBe(false);
            expect(recorded[0]!.headers['X-XSRF-TOKEN']).toBeUndefined();
            expect(recorded[0]!.headers['X-CSRF-TOKEN']).toBeUndefined();
            expect(mockToastWarning).not.toHaveBeenCalled();

            // 3. XHR onabort rejects cleanly.
            scriptQueue = [(xhr) => xhr.onabort?.()];
            await expect(
                uploadAssetFile({
                    file,
                    uploadUrl: '/cp/assets/upload',
                    onProgress: vi.fn(),
                    useFetch: false,
                }),
            ).rejects.toThrow(/aborted/i);

            // 4. XHR ontimeout rejects cleanly.
            scriptQueue = [(xhr) => xhr.ontimeout?.()];
            await expect(
                uploadAssetFile({
                    file,
                    uploadUrl: '/cp/assets/upload',
                    onProgress: vi.fn(),
                    useFetch: false,
                }),
            ).rejects.toThrow(/timed out/i);

            // 5. Cross-origin useFetch branch does not eagerly attach CSRF headers.
            const fetchSpy = vi
                .spyOn(globalThis, 'fetch')
                .mockResolvedValueOnce(new Response(JSON.stringify({ message: 'Denied' }), { status: 403 }));
            await expect(
                uploadAssetFile({
                    file,
                    uploadUrl: 'https://cdn.evil.example/upload',
                    useFetch: true,
                }),
            ).rejects.toThrow(/Denied/i);
            const sentHeaders = fetchSpy.mock.calls[0]![1]?.headers as Record<string, string>;
            expect(sentHeaders['X-XSRF-TOKEN']).toBeUndefined();
            expect(sentHeaders['X-CSRF-TOKEN']).toBeUndefined();
        } finally {
            globalThis.XMLHttpRequest = OriginalXhr;
        }
    });

    it('Fix 9: honors custom STOKE_CP_PREFIX (/admin) across assetApi, TermsRelationField, FocalPointDialog, Entries/Index, and Taxonomies/Index', async () => {
        const script = document.createElement('script');
        script.type = 'application/json';
        script.setAttribute('data-page', 'app');
        script.textContent = JSON.stringify({
            props: { brand: { cpPrefix: '/admin' } },
        });
        document.body.appendChild(script);
        sharedProps.brand.cpPrefix = '/admin';

        const requestedUrls: string[] = [];
        const stubAsset: AssetItemDto = {
            path: 'images/desk.png',
            filename: 'desk.png',
            folder: 'images',
            disk: 'public',
            url: '/img/custom/images/desk.png',
            thumbUrl: '/img/thumb/images/desk.png',
            previewUrl: '/admin/assets/file/images/desk.png',
            downloadUrl: '/admin/assets/file/images/desk.png?download=1',
            mimeType: 'image/png',
            category: 'image',
            isImage: true,
            isRaster: true,
            isSvg: false,
            size: 1024,
            sizeLabel: '1 KB',
            width: 800,
            height: 600,
            dimensions: '800 × 600',
            alt: 'Desk',
            caption: '',
            credit: '',
            missingAlt: false,
            focalPoint: { x: 50, y: 50 },
            focalPointNormalized: [0.5, 0.5],
            updatedAt: '2026-12-20T12:00:00Z',
            updatedLabel: 'just now',
            backlinkCount: 0,
            backlinks: [],
        };

        vi.spyOn(globalThis, 'fetch').mockImplementation(async (input) => {
            const url = String(input);
            requestedUrls.push(url);
            if (url.includes('/assets/folders')) {
                return new Response(
                    JSON.stringify({ ok: true, path: 'images/2026', name: '2026' }),
                    { status: 200, headers: { 'Content-Type': 'application/json' } },
                );
            }
            if (url.includes('/assets/meta') || url.includes('/assets/upload') || url.includes('/assets/crop')) {
                return new Response(
                    JSON.stringify({
                        ok: true,
                        asset: stubAsset,
                        url: stubAsset.url,
                        path: stubAsset.path,
                        renamed: false,
                    }),
                    { status: 200, headers: { 'Content-Type': 'application/json' } },
                );
            }
            if (url.includes('/api/relations/terms')) {
                return new Response(JSON.stringify({ items: [] }), {
                    status: 200,
                    headers: { 'Content-Type': 'application/json' },
                });
            }
            return new Response(JSON.stringify({ ok: true, assets: [], folders: [] }), {
                status: 200,
                headers: { 'Content-Type': 'application/json' },
            });
        });

        await fetchAssetsList();
        await uploadAssetFile({
            file: new File(['x'], 'desk.png', { type: 'image/png' }),
            useFetch: true,
        });
        await updateAssetMeta({ path: 'images/desk.png', alt: 'Desk' });
        await cropAssetFile({
            path: 'images/desk.png',
            crop: { x: 0, y: 0, width: 1, height: 1 },
            outputWidth: 400,
            outputHeight: 300,
            filename: 'desk-400x300',
        });
        await deleteAssetByPath({ path: 'images/desk.png' });
        await createAssetFolder({ name: '2026' });

        expect(requestedUrls).toEqual([
            '/admin/assets',
            '/admin/assets/upload',
            '/admin/assets/meta',
            '/admin/assets/crop',
            '/admin/assets',
            '/admin/assets/folders',
        ]);

        // TermsRelationField fetches `/admin/api/relations/terms`.
        requestedUrls.length = 0;
        const termsView = render(
            <TermsRelationField
                field={{
                    handle: 'tags',
                    display: 'Tags',
                    type: 'terms',
                    required: false,
                    localizable: true,
                    width: 100,
                    isMultiple: true,
                }}
                name="data.tags"
                id="field-tags"
                value={[]}
                onChange={vi.fn()}
            />,
        );
        fireEvent.click(screen.getByRole('button', { name: 'Tags' }));
        await waitFor(() => {
            expect(requestedUrls.some((u) => u.startsWith('/admin/api/relations/terms'))).toBe(true);
        });
        termsView.unmount();

        // FocalPointDialog defaults to `/admin/assets/meta`.
        requestedUrls.length = 0;
        const focalView = render(
            <TooltipProvider>
                <FocalPointDialog
                    open
                    onOpenChange={vi.fn()}
                    asset={stubAsset}
                    canEdit
                />
            </TooltipProvider>,
        );
        fireEvent.click(screen.getByRole('button', { name: /save focal point/i }));
        await waitFor(() => {
            expect(requestedUrls).toContain('/admin/assets/meta');
        });
        focalView.unmount();

        // Entries/Index and Taxonomies/Index links honor `/admin`.
        const entriesView = render(
            <TooltipProvider>
                <EntriesIndex
                    collection={makeCreateEntryPayload().collection}
                    entries={{
                        items: [],
                        total: 0,
                        page: 1,
                        perPage: 25,
                        totalPages: 1,
                        hasPrev: false,
                        hasNext: false,
                    }}
                    filters={{
                        q: '',
                        status: 'all',
                        blueprint: 'all',
                        site: 'default',
                        sort: 'updated_at',
                        dir: 'desc',
                        page: 1,
                        perPage: 25,
                    }}
                    totalInCollection={0}
                />
            </TooltipProvider>,
        );
        expect(screen.getByRole('link', { name: /configure/i })).toHaveAttribute(
            'href',
            '/admin/blueprints',
        );
        entriesView.unmount();

        render(
            <TooltipProvider>
                <TaxonomiesIndex
                    taxonomy={{
                        handle: 'tags',
                        title: 'Tags',
                        singularTitle: 'Tag',
                        route: '/tags/{slug}',
                        collections: [{ handle: 'articles', title: 'Articles' }],
                        usedBySummary: 'Used by Articles',
                        indexUrl: '/admin/taxonomies/tags',
                        createTermUrl: '/admin/api/taxonomies/tags/terms',
                        canManage: true,
                        canConfigure: true,
                        updateUrl: '/admin/taxonomies/tags',
                        bulkUrl: '/admin/taxonomies/tags/bulk',
                        blueprintUrl: null,
                        etag: null,
                        linkedCollections: ['articles'],
                        deletable: false,
                        deleteBlockers: { entryCount: 2, fields: [], globals: [] },
                    }}
                    terms={{
                        items: [
                            {
                                id: 't1',
                                slug: 'rust',
                                title: 'Rust',
                                entryCount: 2,
                                unused: false,
                                usedIn: [{ handle: 'articles', title: 'Articles', count: 2 }],
                                updatedAt: '2026-12-20T12:00:00Z',
                                updatedLabel: 'just now',
                                updatedRelative: 'just now',
                                sourcePath: 'content/taxonomies/tags/rust.yaml',
                                editUrl: '/admin/taxonomies/tags/terms/rust?site=default',
                            },
                        ],
                        total: 1,
                        page: 1,
                        perPage: 25,
                        totalPages: 1,
                        hasPrev: false,
                        hasNext: false,
                    }}
                    filters={{
                        q: '',
                        collection: 'all',
                        usage: 'all',
                        site: 'default',
                        sort: 'entries',
                        dir: 'desc',
                        page: 1,
                        perPage: 25,
                    }}
                    totalInTaxonomy={1}
                    collectionOptions={[{ handle: 'articles', title: 'Articles' }]}
                />
            </TooltipProvider>,
        );
        expect(
            within(screen.getByRole('navigation', { name: 'Breadcrumb' })).getByRole('link', {
                name: 'Taxonomies',
            }),
        ).toHaveAttribute('href', '/admin/taxonomies');
        expect(screen.getByRole('link', { name: 'Articles' })).toHaveAttribute(
            'href',
            '/admin/collections/articles',
        );
    });
});
