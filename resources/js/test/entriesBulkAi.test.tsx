import * as React from 'react';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { TooltipProvider } from '@/components/ui/tooltip';
import type { CollectionEntryRow, CollectionMeta } from '@/types/blueprint';
import type { SharedAiConfig, SharedPageProps, SharedSite } from '@/types/inertia';

const mocks = vi.hoisted(() => ({
    visit: vi.fn(),
    reload: vi.fn(),
    get: vi.fn(),
    post: vi.fn(),
    toast: vi.fn(),
    toastSuccess: vi.fn(),
    toastError: vi.fn(),
    toastWarning: vi.fn(),
}));

let mockPageProps: Record<string, unknown> = {};

vi.mock('sonner', () => ({
    toast: Object.assign((...args: unknown[]) => mocks.toast(...args), {
        success: (...args: unknown[]) => mocks.toastSuccess(...args),
        error: (...args: unknown[]) => mocks.toastError(...args),
        warning: (...args: unknown[]) => mocks.toastWarning(...args),
    }),
}));

vi.mock('@inertiajs/react', () => ({
    Head: ({ title }: { title?: string }) => <title>{title}</title>,
    Link: ({
        href,
        children,
        ...rest
    }: React.AnchorHTMLAttributes<HTMLAnchorElement> & { href: string }) => (
        <a href={href} {...rest}>
            {children}
        </a>
    ),
    router: {
        visit: (...args: unknown[]) => mocks.visit(...args),
        reload: (...args: unknown[]) => mocks.reload(...args),
        get: (...args: unknown[]) => mocks.get(...args),
        post: (...args: unknown[]) => mocks.post(...args),
        on: vi.fn(() => () => {}),
    },
    usePage: () => ({ props: mockPageProps }),
}));

import EntriesIndex from '@/pages/Entries/Index';

const SITE_EN: SharedSite = {
    handle: 'default',
    name: 'Fieldnotes Journal',
    locale: 'en',
    urlPrefix: '/',
    domain: 'fieldnotes.dev',
    monogram: 'FF',
    isDefault: true,
};

const SITE_FR: SharedSite = {
    handle: 'fr',
    name: 'Fieldnotes FR',
    locale: 'fr',
    urlPrefix: '/fr',
    domain: 'fieldnotes.dev',
    monogram: 'FR',
    isDefault: false,
};

function makeAi(enabled: boolean): SharedAiConfig {
    return {
        enabled,
        draftOnlyPolicy: true,
        modelTier: 'balanced',
        capabilities: {
            text: enabled,
            embeddings: enabled,
            classification: enabled,
            images: enabled,
            audio: enabled,
            transcription: enabled,
            altText: enabled,
        },
        semanticSearchEnabled: enabled,
        dailyTokenUsage: 0,
        dailyTokenBudget: 100000,
    };
}

function setSharedProps(opts: { aiEnabled: boolean; multiSite?: boolean }) {
    const sites = opts.multiSite ? [SITE_EN, SITE_FR] : [SITE_EN];
    const shared: SharedPageProps = {
        brand: { name: 'Fieldnotes Journal', accentHex: '#1B1B1F', cpPrefix: '/cp' },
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
            collections: [{ handle: 'articles', title: 'Articles', entryCount: 2 }],
            taxonomies: [],
            globals: [],
            navigationsCount: 0,
            assetsCount: 0,
            git: { enabled: false, branch: 'main', ahead: 0, syncedLabel: 'local' },
        },
        sites,
        activeSite: SITE_EN,
        flash: {},
        errors: {},
        aiPendingCount: 1,
        ai: makeAi(opts.aiEnabled),
    };
    mockPageProps = shared as unknown as Record<string, unknown>;
}

function makeCollection(opts: { canEdit?: boolean; multiSite?: boolean } = {}): CollectionMeta {
    return {
        handle: 'articles',
        title: 'Articles',
        singularTitle: 'Article',
        route: '/blog/{year}/{slug}',
        dated: true,
        structured: false,
        sortDir: 'desc',
        contentDir: 'content/collections/articles/',
        createUrl: '/cp/collections/articles/create',
        indexUrl: '/cp/collections/articles',
        bulkUrl: '/cp/collections/articles/bulk',
        blueprints: [{ key: 'article', handle: 'article', title: 'Article' }],
        sites: opts.multiSite
            ? [
                  { handle: 'default', name: 'Fieldnotes Journal', locale: 'en', code: 'EN' },
                  { handle: 'fr', name: 'Fieldnotes FR', locale: 'fr', code: 'FR' },
              ]
            : [{ handle: 'default', name: 'Fieldnotes Journal', locale: 'en', code: 'EN' }],
        permissions: {
            canCreate: true,
            canEdit: opts.canEdit ?? true,
            canPublish: true,
            canDelete: true,
        },
    };
}

const SAMPLE_ROWS: CollectionEntryRow[] = [
    {
        id: 'e1',
        title: 'Designing calm data tables',
        slug: 'calm-tables',
        uri: '/blog/2026/calm-tables',
        blueprint: 'article',
        blueprintTitle: 'Article',
        status: 'published',
        origin: 'manual',
        originLabel: 'Manual',
        authorName: 'Elena Vance',
        authorInitials: 'EV',
        updatedAt: '2026-12-20T10:00:00Z',
        updatedLabel: 'Today, 10:00',
        updatedRelative: '10m ago',
        sourcePath: 'content/collections/articles/calm-tables.md',
        etag: 'etag-1',
        editUrl: '/cp/collections/articles/entries/e1',
        backlinks: [],
    },
    {
        id: 'e2',
        title: 'Zero-JS templates with MiniJinja',
        slug: 'zero-js-templates',
        uri: '/blog/2026/zero-js-templates',
        blueprint: 'article',
        blueprintTitle: 'Article',
        status: 'draft',
        origin: 'manual',
        originLabel: 'Manual',
        authorName: 'Theo Brennan',
        authorInitials: 'TB',
        updatedAt: '2026-12-19T10:00:00Z',
        updatedLabel: 'Yesterday, 10:00',
        updatedRelative: '1d ago',
        sourcePath: 'content/collections/articles/zero-js-templates.md',
        etag: 'etag-2',
        editUrl: '/cp/collections/articles/entries/e2',
        backlinks: [],
    },
];

function renderIndex(opts: { canEdit?: boolean; multiSite?: boolean } = {}) {
    return render(
        <TooltipProvider>
            <EntriesIndex
                collection={makeCollection(opts)}
                entries={{
                    items: SAMPLE_ROWS,
                    total: SAMPLE_ROWS.length,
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
                totalInCollection={SAMPLE_ROWS.length}
            />
        </TooltipProvider>,
    );
}

beforeEach(() => {
    vi.clearAllMocks();
});

afterEach(() => {
    vi.unstubAllGlobals();
});

describe('T10.5 Entries/Index bulk AI dropdown menu', () => {
    it('dispatches /seo/bulk and /translate/bulk when AI is enabled, toasts with Inbox link, clears selection, and reloads aiPendingCount', async () => {
        setSharedProps({ aiEnabled: true, multiSite: true });
        const fetchMock = vi.fn(async (url: string) => {
            if (url.endsWith('/api/ai/entries/articles/seo/bulk')) {
                return new Response(
                    JSON.stringify({
                        ok: true,
                        workflowRunId: 'wf_seo_1',
                        alreadyRunning: false,
                        totalCount: 2,
                        status: 'queued',
                        inboxUrl: '/cp/ai-inbox?tab=seo',
                        message: 'Queued SEO metadata generation for 2 entries.',
                    }),
                    { status: 202, headers: { 'Content-Type': 'application/json' } },
                );
            }
            if (url.endsWith('/api/ai/entries/articles/translate/bulk')) {
                return new Response(
                    JSON.stringify({
                        ok: true,
                        queuedCount: 2,
                        alreadyRunningCount: 0,
                        skippedCount: 0,
                        failedCount: 0,
                        inboxUrl: '/cp/ai-inbox?tab=drafts',
                    }),
                    { status: 202, headers: { 'Content-Type': 'application/json' } },
                );
            }
            return new Response(JSON.stringify({ ok: false }), { status: 500 });
        });
        vi.stubGlobal('fetch', fetchMock);

        const user = userEvent.setup();
        renderIndex({ multiSite: true });

        // Select both rows -> floating bulk bar with compact AI menu appears
        fireEvent.click(screen.getByRole('checkbox', { name: 'Select all rows' }));
        expect(screen.getByText('2 selected')).toBeInTheDocument();

        await user.click(screen.getByTestId('bulk-ai-menu-btn'));
        await user.click(await screen.findByTestId('bulk-ai-fill-seo-item'));

        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledWith(
                '/cp/api/ai/entries/articles/seo/bulk',
                expect.objectContaining({
                    method: 'POST',
                    body: JSON.stringify({ entryIds: ['e1', 'e2'], site: 'default' }),
                }),
            );
        });
        expect(mocks.toastSuccess).toHaveBeenCalledWith(
            'Queued SEO metadata generation for 2 entries.',
            expect.objectContaining({
                action: expect.objectContaining({ label: 'Open Inbox' }),
            }),
        );
        // Triggering the toast action visits AI Inbox SEO tab
        const seoToastOpts = mocks.toastSuccess.mock.calls[0]?.[1] as {
            action?: { onClick: () => void };
        };
        seoToastOpts?.action?.onClick();
        expect(mocks.visit).toHaveBeenCalledWith('/cp/ai-inbox?tab=seo');
        expect(mocks.reload).toHaveBeenCalledWith({ only: ['aiPendingCount'] });
        expect(screen.queryByText('2 selected')).not.toBeInTheDocument();

        // Select both rows again and run Draft missing locales
        fireEvent.click(screen.getByRole('checkbox', { name: 'Select all rows' }));
        await user.click(screen.getByTestId('bulk-ai-menu-btn'));
        await user.click(await screen.findByTestId('bulk-ai-translate-item'));

        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledWith(
                '/cp/api/ai/entries/articles/translate/bulk',
                expect.objectContaining({
                    method: 'POST',
                    body: JSON.stringify({ entryIds: ['e1', 'e2'] }),
                }),
            );
        });
        expect(mocks.toastSuccess).toHaveBeenCalledWith(
            'Queued 2 locale drafts in AI / MCP Inbox.',
            expect.objectContaining({
                action: expect.objectContaining({ label: 'Open Inbox' }),
            }),
        );
        const translateToastOpts = mocks.toastSuccess.mock.calls[1]?.[1] as {
            action?: { onClick: () => void };
        };
        translateToastOpts?.action?.onClick();
        expect(mocks.visit).toHaveBeenCalledWith('/cp/ai-inbox?tab=drafts');
    });

    it('hides Draft missing locales on single-site collections and hides bulk AI menu without entries.edit', async () => {
        setSharedProps({ aiEnabled: true, multiSite: false });
        const user = userEvent.setup();
        const { unmount } = renderIndex({ multiSite: false, canEdit: true });

        fireEvent.click(screen.getByRole('checkbox', { name: 'Select all rows' }));
        await user.click(screen.getByTestId('bulk-ai-menu-btn'));
        expect(await screen.findByTestId('bulk-ai-fill-seo-item')).toBeInTheDocument();
        expect(screen.queryByTestId('bulk-ai-translate-item')).not.toBeInTheDocument();
        unmount();

        // Without entries.edit, bulk AI menu is hidden
        renderIndex({ multiSite: true, canEdit: false });
        fireEvent.click(screen.getByRole('checkbox', { name: 'Select all rows' }));
        expect(screen.queryByTestId('bulk-ai-menu-btn')).not.toBeInTheDocument();
    });

    it('offers site-identified Copy SEO & translation MCP prompts in zero-API-key mode', async () => {
        setSharedProps({ aiEnabled: false, multiSite: true });
        const user = userEvent.setup();
        const writeText = vi.fn().mockResolvedValue(undefined);
        Object.defineProperty(navigator, 'clipboard', {
            value: { writeText },
            configurable: true,
        });

        renderIndex({ multiSite: true });

        fireEvent.click(screen.getByRole('checkbox', { name: 'Select all rows' }));
        await user.click(screen.getByTestId('bulk-ai-menu-btn'));
        expect(screen.queryByTestId('bulk-ai-fill-seo-item')).not.toBeInTheDocument();
        await user.click(await screen.findByTestId('bulk-ai-copy-seo-prompt-item'));

        await waitFor(() => {
            expect(writeText).toHaveBeenCalledWith(
                'On Fieldnotes Journal (https://fieldnotes.dev), run the Stoke MCP prompt `fill_seo_metadata` with collection="articles", site="default" (focusing on entry IDs: e1, e2), and save updates via `upsert_entry`.',
            );
        });
        expect(mocks.toastSuccess).toHaveBeenCalledWith('Copied SEO MCP prompt to clipboard.');

        await user.click(screen.getByTestId('bulk-ai-menu-btn'));
        await user.click(await screen.findByTestId('bulk-ai-copy-translate-prompt-item'));

        await waitFor(() => {
            expect(writeText).toHaveBeenCalledWith(
                'On Fieldnotes Journal (https://fieldnotes.dev), run the Stoke MCP prompt `translate_missing_locales` with collection="articles", source_site="default", target_sites="fr" (focusing on entry IDs: e1, e2), and save translated drafts via `upsert_entry`.',
            );
        });
        expect(mocks.toastSuccess).toHaveBeenCalledWith(
            'Copied translation MCP prompt to clipboard.',
        );
    });

    it('handles empty, already-running, and error responses cleanly for bulk SEO and translation', async () => {
        setSharedProps({ aiEnabled: true, multiSite: true });
        let seoCallCount = 0;
        let translateCallCount = 0;
        const fetchMock = vi.fn(async (url: string) => {
            if (url.endsWith('/seo/bulk')) {
                seoCallCount += 1;
                if (seoCallCount === 1) {
                    return new Response(
                        JSON.stringify({
                            ok: true,
                            workflowRunId: 'wf_dup',
                            alreadyRunning: true,
                            totalCount: 2,
                            status: 'queued',
                            message: 'Batch already running.',
                        }),
                        { status: 200, headers: { 'Content-Type': 'application/json' } },
                    );
                }
                if (seoCallCount === 2) {
                    return new Response(
                        JSON.stringify({
                            ok: true,
                            totalCount: 0,
                            status: 'empty',
                            message: 'No entries missing SEO.',
                        }),
                        { status: 200, headers: { 'Content-Type': 'application/json' } },
                    );
                }
                return new Response(
                    JSON.stringify({ ok: false, message: 'Daily token budget reached.' }),
                    { status: 429, headers: { 'Content-Type': 'application/json' } },
                );
            }
            if (url.endsWith('/translate/bulk')) {
                translateCallCount += 1;
                if (translateCallCount === 1) {
                    return new Response(
                        JSON.stringify({
                            ok: true,
                            queuedCount: 0,
                            alreadyRunningCount: 2,
                            skippedCount: 0,
                            failedCount: 0,
                        }),
                        { status: 200, headers: { 'Content-Type': 'application/json' } },
                    );
                }
                if (translateCallCount === 2) {
                    return new Response(
                        JSON.stringify({
                            ok: true,
                            queuedCount: 0,
                            alreadyRunningCount: 0,
                            skippedCount: 2,
                            failedCount: 0,
                        }),
                        { status: 200, headers: { 'Content-Type': 'application/json' } },
                    );
                }
                return new Response(
                    JSON.stringify({ ok: false, message: 'AI translation disabled.' }),
                    { status: 403, headers: { 'Content-Type': 'application/json' } },
                );
            }
            return new Response(JSON.stringify({ ok: false }), { status: 500 });
        });
        vi.stubGlobal('fetch', fetchMock);

        const user = userEvent.setup();
        renderIndex({ multiSite: true });

        // 1. SEO already running
        fireEvent.click(screen.getByRole('checkbox', { name: 'Select all rows' }));
        await user.click(screen.getByTestId('bulk-ai-menu-btn'));
        await user.click(await screen.findByTestId('bulk-ai-fill-seo-item'));
        await waitFor(() =>
            expect(mocks.toast).toHaveBeenCalledWith(
                'Batch already running.',
                expect.objectContaining({ action: expect.any(Object) }),
            ),
        );

        // 2. SEO empty
        fireEvent.click(screen.getByRole('checkbox', { name: 'Select all rows' }));
        await user.click(screen.getByTestId('bulk-ai-menu-btn'));
        await user.click(await screen.findByTestId('bulk-ai-fill-seo-item'));
        await waitFor(() => expect(mocks.toast).toHaveBeenCalledWith('No entries missing SEO.'));

        // 3. SEO error
        fireEvent.click(screen.getByRole('checkbox', { name: 'Select all rows' }));
        await user.click(screen.getByTestId('bulk-ai-menu-btn'));
        await user.click(await screen.findByTestId('bulk-ai-fill-seo-item'));
        await waitFor(() =>
            expect(mocks.toastError).toHaveBeenCalledWith('Daily token budget reached.'),
        );

        // 4. Translate already running
        await user.click(screen.getByTestId('bulk-ai-menu-btn'));
        await user.click(await screen.findByTestId('bulk-ai-translate-item'));
        await waitFor(() =>
            expect(mocks.toast).toHaveBeenCalledWith(
                '2 locale translations are already running.',
                expect.objectContaining({ action: expect.any(Object) }),
            ),
        );

        // 5. Translate all skipped
        fireEvent.click(screen.getByRole('checkbox', { name: 'Select all rows' }));
        await user.click(screen.getByTestId('bulk-ai-menu-btn'));
        await user.click(await screen.findByTestId('bulk-ai-translate-item'));
        await waitFor(() =>
            expect(mocks.toast).toHaveBeenCalledWith(
                'Selected entries already have drafts or translations for configured locales.',
            ),
        );

        // 6. Translate error
        fireEvent.click(screen.getByRole('checkbox', { name: 'Select all rows' }));
        await user.click(screen.getByTestId('bulk-ai-menu-btn'));
        await user.click(await screen.findByTestId('bulk-ai-translate-item'));
        await waitFor(() =>
            expect(mocks.toastError).toHaveBeenCalledWith('AI translation disabled.'),
        );
    });

    it('hides translate on single-site collections inside multi-site projects, disables Publish & Delete while AI runs, and resolves filtered site URL for MCP prompts', async () => {
        // Multi-site project (`page.props.sites` has 2 sites), but collection has only 1 site!
        setSharedProps({ aiEnabled: true, multiSite: true });
        const user = userEvent.setup();
        const { unmount } = renderIndex({ multiSite: false, canEdit: true });

        fireEvent.click(screen.getByRole('checkbox', { name: 'Select all rows' }));
        await user.click(screen.getByTestId('bulk-ai-menu-btn'));
        expect(await screen.findByTestId('bulk-ai-fill-seo-item')).toBeInTheDocument();
        expect(screen.queryByTestId('bulk-ai-translate-item')).not.toBeInTheDocument();

        // While bulk AI request is in flight, Publish and Delete must be disabled alongside Move to Draft.
        let resolveFetch: ((r: Response) => void) | undefined;
        const pendingFetch = vi.fn(
            () =>
                new Promise<Response>((resolve) => {
                    resolveFetch = resolve;
                }),
        );
        vi.stubGlobal('fetch', pendingFetch);

        await user.click(screen.getByTestId('bulk-ai-fill-seo-item'));
        await waitFor(() => {
            expect(screen.getByRole('button', { name: 'Publish' })).toBeDisabled();
            expect(screen.getByRole('button', { name: 'Delete' })).toBeDisabled();
        });
        if (resolveFetch) {
            resolveFetch(
                new Response(
                    JSON.stringify({ ok: true, status: 'empty', totalCount: 0, message: 'None.' }),
                    { status: 200, headers: { 'Content-Type': 'application/json' } },
                ),
            );
        }
        await waitFor(() => {
            expect(mocks.toast).toHaveBeenCalledWith('None.');
        });
        unmount();

        // Zero-key MCP prompt resolves siteUrl from filtered `filters.site` (`fr` -> `/fr`), not activeSite.
        setSharedProps({ aiEnabled: false, multiSite: true });
        const writeText = vi.fn().mockResolvedValue(undefined);
        Object.defineProperty(navigator, 'clipboard', {
            value: { writeText },
            configurable: true,
        });

        render(
            <TooltipProvider>
                <EntriesIndex
                    collection={makeCollection({ multiSite: true })}
                    entries={{
                        items: SAMPLE_ROWS,
                        total: SAMPLE_ROWS.length,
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
                        site: 'fr',
                        sort: 'updated_at',
                        dir: 'desc',
                        page: 1,
                        perPage: 25,
                    }}
                    totalInCollection={SAMPLE_ROWS.length}
                />
            </TooltipProvider>,
        );

        fireEvent.click(screen.getByRole('checkbox', { name: 'Select all rows' }));
        await user.click(screen.getByTestId('bulk-ai-menu-btn'));
        await user.click(await screen.findByTestId('bulk-ai-copy-seo-prompt-item'));
        await waitFor(() => {
            expect(writeText).toHaveBeenCalledWith(
                'On Fieldnotes Journal (https://fieldnotes.dev/fr), run the Stoke MCP prompt `fill_seo_metadata` with collection="articles", site="fr" (focusing on entry IDs: e1, e2), and save updates via `upsert_entry`.',
            );
        });
    });
});
