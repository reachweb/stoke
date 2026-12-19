import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
    buildEntryFieldDiffs,
    FieldDiffViewer,
} from '@/components/studio/FieldDiffViewer';
import {
    LivePreviewPane,
    type PreviewSessionState,
} from '@/components/studio/LivePreviewPane';
import {
    RevisionsDrawer,
    type RevisionsIndexResponse,
} from '@/components/studio/RevisionsDrawer';
import { TooltipProvider } from '@/components/ui/tooltip';
import { morphPreviewIframe } from '@/lib/previewMorph';
import type { ResolvedFieldDef } from '@/types/blueprint';

function makeMockResponse(body: unknown, init?: { status?: number; contentType?: string }): Response {
    const status = init?.status ?? 200;
    const isString = typeof body === 'string';
    const textBody = isString ? body : JSON.stringify(body);
    return new Response(textBody, {
        status,
        headers: {
            'Content-Type': init?.contentType ?? (isString ? 'text/html; charset=utf-8' : 'application/json'),
        },
    });
}

function makePreviewSession(overrides: Partial<PreviewSessionState> = {}): PreviewSessionState {
    return {
        token: '01JPREVTOKEN00000000000001',
        previewUrl: '/cp/preview/01JPREVTOKEN00000000000001',
        channel: 'cp.preview.01JPREVTOKEN00000000000001',
        collection: 'articles',
        entryId: '01JENTRY000000000000000001',
        site: 'default',
        uri: '/articles/field-types-every-day',
        version: 1,
        lastGoodVersion: 1,
        renderUs: 1400,
        hasErrors: false,
        hasRenderError: false,
        hasLastGoodHtml: true,
        layoutSignature: 'sig-v1',
        warnings: [],
        renderError: null,
        isUnsavedOverlay: true,
        updatedAt: '2026-12-19T08:08:00Z',
        lastGoodAt: '2026-12-19T08:08:00Z',
        ...overrides,
    };
}

function createSameOriginIframeFixture(initialHtml: string): {
    iframe: HTMLIFrameElement;
    scrollToSpy: ReturnType<typeof vi.fn>;
} {
    const doc = new DOMParser().parseFromString(initialHtml, 'text/html');
    Object.defineProperty(doc, 'readyState', { value: 'complete', configurable: true });

    const scrollToSpy = vi.fn();
    const fakeWindow = {
        scrollX: 0,
        scrollY: 320,
        scrollTo: scrollToSpy,
    } as unknown as Window;

    const iframe = document.createElement('iframe');
    Object.defineProperty(iframe, 'contentDocument', { value: doc, configurable: true });
    Object.defineProperty(iframe, 'contentWindow', { value: fakeWindow, configurable: true });
    return { iframe, scrollToSpy };
}

afterEach(() => {
    vi.restoreAllMocks();
});

// ============================================================================
// 1. Idiomorph Preview Morphing Bridge & Reload Fallbacks (`T5.2`)
// ============================================================================

describe('T5.2 previewMorph (Idiomorph + Reload Fallbacks)', () => {
    it('morphs matching-layout iframe DOM in place and preserves window & nested scroll positions', () => {
        const initialHtml = `<!doctype html>
            <html lang="en" data-stoke-layout="article">
                <head>
                    <title>Old Title</title>
                    <link rel="stylesheet" href="/assets/app.css">
                </head>
                <body>
                    <h1 id="headline">Old Title</h1>
                    <div id="toc" data-preview-scroll-key="toc">TOC</div>
                </body>
            </html>`;
        const nextHtml = `<!doctype html>
            <html lang="en" data-stoke-layout="article">
                <head>
                    <title>Updated Live Title</title>
                    <link rel="stylesheet" href="/assets/app.css">
                </head>
                <body>
                    <h1 id="headline">Updated Live Title</h1>
                    <div id="toc" data-preview-scroll-key="toc">TOC Updated</div>
                </body>
            </html>`;

        const { iframe, scrollToSpy } = createSameOriginIframeFixture(initialHtml);
        const toc = iframe.contentDocument!.getElementById('toc') as HTMLElement;
        toc.scrollTop = 145;

        const reloadSpy = vi.fn();
        const result = morphPreviewIframe(iframe, nextHtml, reloadSpy);

        expect(result).toEqual({ mode: 'morphed' });
        expect(reloadSpy).not.toHaveBeenCalled();
        expect(iframe.contentDocument!.getElementById('headline')?.textContent).toBe(
            'Updated Live Title',
        );
        expect(scrollToSpy).toHaveBeenCalledWith({ left: 0, top: 320, behavior: 'instant' });
        expect(iframe.contentDocument!.getElementById('toc')?.scrollTop).toBe(145);
    });

    it('falls back to scroll-restoring reload when layout, script, or stylesheet changes', () => {
        const baseHtml = `<!doctype html>
            <html lang="en" data-stoke-layout="article">
                <head>
                    <link rel="stylesheet" href="/assets/app.css">
                    <script src="/assets/base.js"></script>
                </head>
                <body><h1>Hello</h1></body>
            </html>`;

        // 1. Layout changed
        {
            const { iframe } = createSameOriginIframeFixture(baseHtml);
            const reloadSpy = vi.fn();
            const res = morphPreviewIframe(
                iframe,
                baseHtml.replace('data-stoke-layout="article"', 'data-stoke-layout="landing"'),
                reloadSpy,
            );
            expect(res).toEqual({ mode: 'reloaded', reason: 'layout_changed' });
            expect(reloadSpy).toHaveBeenCalledWith(0, 320);
        }

        // 2. Script changed
        {
            const { iframe } = createSameOriginIframeFixture(baseHtml);
            const reloadSpy = vi.fn();
            const res = morphPreviewIframe(
                iframe,
                baseHtml.replace('/assets/base.js', '/assets/interactive.js'),
                reloadSpy,
            );
            expect(res).toEqual({ mode: 'reloaded', reason: 'script_changed' });
            expect(reloadSpy).toHaveBeenCalledWith(0, 320);
        }

        // 3. Stylesheet changed
        {
            const { iframe } = createSameOriginIframeFixture(baseHtml);
            const reloadSpy = vi.fn();
            const res = morphPreviewIframe(
                iframe,
                baseHtml.replace('/assets/app.css', '/assets/theme-dark.css'),
                reloadSpy,
            );
            expect(res).toEqual({ mode: 'reloaded', reason: 'stylesheet_changed' });
            expect(reloadSpy).toHaveBeenCalledWith(0, 320);
        }
    });
});

// ============================================================================
// 2. LivePreviewPane Component States (`frame:x3jnuw562v`, `7fnm3b0owy`, `0pw8gcnwuv`)
// ============================================================================

describe('T5.2 LivePreviewPane', () => {
    it('renders healthy split preview with viewport switcher, latency readout, and unsaved badge', async () => {
        const fetchMock = vi.fn<typeof fetch>(async (input) => {
            const url = String(input);
            if (url.endsWith('/cp/preview/session')) {
                return makeMockResponse(makePreviewSession());
            }
            return makeMockResponse({ ok: true });
        });

        render(
            <TooltipProvider>
                <LivePreviewPane
                    collection="articles"
                    entryId="01JENTRY000000000000000001"
                    site="default"
                    blueprint="collections/articles/article"
                    slug="field-types-every-day"
                    status="draft"
                    publishedAt={null}
                    data={{ title: 'Field types we use every day' }}
                    bodyMarkdown=""
                    isDirty
                    fetchImpl={fetchMock}
                    realtimeStatusOverride="connected"
                    pollIntervalMs={0}
                />
            </TooltipProvider>,
        );

        await waitFor(() => {
            expect(screen.getByText('Idiomorph · 1.4ms')).toBeInTheDocument();
        });
        expect(screen.getByText('/articles/field-types-every-day')).toBeInTheDocument();
        expect(screen.getByText('Unsaved Draft Overlay')).toBeInTheDocument();

        const iframe = screen.getByTitle('Live preview') as HTMLIFrameElement;
        expect(iframe.getAttribute('src')).toBe('/cp/preview/01JPREVTOKEN00000000000001?v=1');
        expect(iframe.hasAttribute('sandbox')).toBe(false);

        // Switch viewport to Tablet (768px) and Mobile (390px)
        const viewportWrap = iframe.parentElement as HTMLElement;
        expect(viewportWrap.getAttribute('data-preview-viewport')).toBe('desktop');

        fireEvent.click(screen.getByRole('button', { name: 'Tablet viewport (768px)' }));
        expect(viewportWrap.getAttribute('data-preview-viewport')).toBe('tablet');

        fireEvent.click(screen.getByRole('button', { name: 'Mobile viewport (390px)' }));
        expect(viewportWrap.getAttribute('data-preview-viewport')).toBe('mobile');
    });

    it('renders render error card above stale non-blurred preview (frame:7fnm3b0owy)', async () => {
        let pushCount = 0;
        const fetchMock = vi.fn<typeof fetch>(async (input) => {
            const url = String(input);
            if (url.endsWith('/cp/preview/session')) {
                return makeMockResponse(
                    makePreviewSession({
                        version: 2,
                        lastGoodVersion: 1,
                        hasErrors: true,
                        hasRenderError: true,
                        hasLastGoodHtml: true,
                        renderError: {
                            template: 'templates/articles/show.html',
                            line: 24,
                            message: 'undefined variable: related_entries',
                            occurredAt: new Date(Date.now() - 40_000).toISOString(),
                        },
                        lastGoodAt: new Date(Date.now() - 40_000).toISOString(),
                    }),
                );
            }
            if (url.includes('/cp/preview/01JPREVTOKEN')) {
                pushCount += 1;
                return makeMockResponse(
                    makePreviewSession({
                        version: 3,
                        hasErrors: false,
                        hasRenderError: false,
                        renderError: null,
                        renderUs: 900,
                    }),
                );
            }
            return makeMockResponse({ ok: true });
        });

        render(
            <TooltipProvider>
                <LivePreviewPane
                    collection="articles"
                    entryId="01JENTRY000000000000000001"
                    site="default"
                    blueprint="collections/articles/article"
                    slug="field-types-every-day"
                    status="draft"
                    publishedAt={null}
                    data={{ title: 'Field types we use every day' }}
                    bodyMarkdown=""
                    isDirty
                    fetchImpl={fetchMock}
                    realtimeStatusOverride="connected"
                    pollIntervalMs={0}
                />
            </TooltipProvider>,
        );

        await waitFor(() => {
            expect(screen.getByText('Render failed')).toBeInTheDocument();
        });
        expect(screen.getByText("This page couldn't be rendered")).toBeInTheDocument();
        expect(screen.getByText(/templates\/articles\/show\.html:24/)).toBeInTheDocument();
        expect(screen.getByText(/undefined variable: related_entries/)).toBeInTheDocument();
        expect(screen.getByText(/Your edits are safe\./)).toBeInTheDocument();

        const iframe = screen.getByTitle('Live preview');
        expect(iframe.parentElement?.getAttribute('data-preview-stale')).toBe('true');

        // Clicking "Try again" retries and clears the error banner.
        fireEvent.click(screen.getByRole('button', { name: /Try again/i }));
        await waitFor(() => {
            expect(pushCount).toBeGreaterThanOrEqual(1);
            expect(screen.queryByText("This page couldn't be rendered")).not.toBeInTheDocument();
        });
    });

    it('renders slim amber reconnecting banner and toolbar status when Reverb drops (frame:0pw8gcnwuv)', async () => {
        const fetchMock = vi.fn<typeof fetch>(async (input) => {
            const url = String(input);
            if (url.endsWith('/cp/preview/session')) {
                return makeMockResponse(makePreviewSession());
            }
            return makeMockResponse(makePreviewSession());
        });

        render(
            <TooltipProvider>
                <LivePreviewPane
                    collection="articles"
                    entryId="01JENTRY000000000000000001"
                    site="default"
                    blueprint="collections/articles/article"
                    slug="field-types-every-day"
                    status="draft"
                    publishedAt={null}
                    data={{ title: 'Field types we use every day' }}
                    bodyMarkdown=""
                    isDirty
                    fetchImpl={fetchMock}
                    realtimeStatusOverride="reconnecting"
                    pollIntervalMs={0}
                />
            </TooltipProvider>,
        );

        await waitFor(() => {
            expect(screen.getByText('Reconnecting…')).toBeInTheDocument();
        });
        expect(screen.getByText(/Live connection lost\./)).toBeInTheDocument();
        expect(
            screen.getByText(/The preview now refreshes every 1\.5s while we reconnect\./),
        ).toBeInTheDocument();
        expect(screen.getByRole('button', { name: 'Reconnect now' })).toBeInTheDocument();
    });

    it('re-mints a fresh preview session when Try again is clicked after initial boot error', async () => {
        let attempts = 0;
        const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
            const url = String(input);
            if (url.endsWith('/cp/preview/session') && init?.method === 'POST') {
                attempts += 1;
                if (attempts === 1) {
                    return new Response('Server error', { status: 503 });
                }
                return new Response(JSON.stringify(makePreviewSession({ version: 1, renderUs: 400 })), {
                    status: 200,
                    headers: { 'Content-Type': 'application/json' },
                });
            }
            return new Response('{}', { status: 200 });
        }) as unknown as typeof fetch;

        render(
            <TooltipProvider>
                <LivePreviewPane
                    collection="articles"
                    entryId="01JENTRY000000000000000001"
                    site="default"
                    blueprint="collections/articles/article"
                    slug="field-types-every-day"
                    status="draft"
                    publishedAt={null}
                    data={{ title: 'Draft Title' }}
                    bodyMarkdown=""
                    isDirty
                    realtimeStatusOverride="connected"
                    pollIntervalMs={0}
                    fetchImpl={fetchMock}
                />
            </TooltipProvider>,
        );

        expect(
            await screen.findByText('Could not start live preview (HTTP 503).'),
        ).toBeInTheDocument();

        fireEvent.click(screen.getByRole('button', { name: 'Try again' }));

        await waitFor(() => {
            expect(attempts).toBe(2);
            expect(screen.getByText('Idiomorph · 400µs')).toBeInTheDocument();
        });
    });
});

// ============================================================================
// 3. Reusable FieldDiffViewer (`T5.5` — Side-by-Side & Unified, Scalar/MD/Aesop/Replicator)
// ============================================================================

describe('T5.5 FieldDiffViewer', () => {
    const blueprintFields: ResolvedFieldDef[] = [
        { handle: 'title', display: 'Title', type: 'text' },
        { handle: 'summary', display: 'Summary', type: 'textarea' },
        { handle: 'body', display: 'Body', type: 'aesop' },
        { handle: 'sections', display: 'Sections', type: 'replicator' },
    ];

    const leftData = {
        title: 'Field types we reach for daily',
        summary: 'The five fields behind nearly all our blueprints.',
        body: [
            {
                kind: 'prose',
                node: {
                    type: 'paragraph',
                    content: [{ type: 'text', text: 'Most blueprints reach for five fields.' }],
                },
            },
            {
                kind: 'set',
                id: 'set-callout-1',
                type: 'callout',
                enabled: true,
                values: { heading: 'Start with fewer fields', body: 'Add a field when asked.' },
            },
        ],
        sections: [
            { id: 'hero-1', type: 'hero', enabled: true, heading: 'Old Hero' },
            { id: 'cta-1', type: 'cta', enabled: true, label: 'Keep Me' },
        ],
    };

    const rightData = {
        title: 'Field types we use every day',
        summary: 'The six fields behind most of our blueprints.',
        body: [
            {
                kind: 'prose',
                node: {
                    type: 'paragraph',
                    content: [{ type: 'text', text: 'Most blueprints reach for six fields.' }],
                },
            },
            {
                kind: 'set',
                id: 'set-callout-1',
                type: 'callout',
                enabled: true,
                values: { heading: 'Start with fewer fields', body: 'Add a field when asked.' },
            },
        ],
        sections: [
            { id: 'hero-1', type: 'hero', enabled: true, heading: 'New Hero' },
            { id: 'cta-1', type: 'cta', enabled: true, label: 'Keep Me' },
        ],
    };

    it('renders side-by-side tokenized diffs across scalar, Aesop prose, and Replicator blocks with unchanged block foldouts', () => {
        const fields = buildEntryFieldDiffs({
            leftData,
            rightData,
            blueprintFields,
        });

        render(
            <FieldDiffViewer
                fields={fields}
                leftLabel="Rev #11"
                rightLabel="Current (#12)"
                viewMode="side-by-side"
            />,
        );

        expect(screen.getByText('4 fields differ')).toBeInTheDocument();
        expect(screen.getByText('title')).toBeInTheDocument();
        expect(screen.getByText('summary')).toBeInTheDocument();
        expect(screen.getByText('body')).toBeInTheDocument();
        expect(screen.getByText('sections')).toBeInTheDocument();

        // Unchanged Aesop inline Callout block folds into expandable summary matching frame:gf41rk97bi.
        const unchangedBtn = screen.getByRole('button', { name: /1 unchanged block: Callout/i });
        expect(unchangedBtn).toBeInTheDocument();
        fireEvent.click(unchangedBtn);
        expect(screen.getByText(/Start with fewer fields/)).toBeInTheDocument();

        // Unchanged Replicator CTA block also folds cleanly.
        expect(screen.getByRole('button', { name: /1 unchanged block: Cta/i })).toBeInTheDocument();
    });

    it('renders Unified diff layout cleanly with +/- gutters', () => {
        const fields = buildEntryFieldDiffs({
            leftData: { title: 'Old headline' },
            rightData: { title: 'New headline' },
            leftBodyMarkdown: 'Line one\nOld line two',
            rightBodyMarkdown: 'Line one\nNew line two',
            blueprintFields: [{ handle: 'title', display: 'Title', type: 'text' }],
        });

        const { container } = render(
            <FieldDiffViewer
                fields={fields}
                leftLabel="Rev #1"
                rightLabel="Current (#2)"
                viewMode="unified"
            />,
        );

        expect(container.querySelector('[data-view-mode="unified"]')).toBeInTheDocument();
        expect(screen.getByText('2 fields differ')).toBeInTheDocument();
        expect(screen.getByText('body_markdown')).toBeInTheDocument();
    });
});

// ============================================================================
// 4. RevisionsDrawer & Restore Confirmation Dialog (`frame:gf41rk97bi`, `frame:2pbre0d4qv`)
// ============================================================================

describe('T5.5 RevisionsDrawer', () => {
    const sampleResponse: RevisionsIndexResponse = {
        entryId: '01JENTRY000000000000000001',
        collection: 'articles',
        site: 'default',
        siteDomain: 'fieldnotes.dev',
        current: {
            id: '01JENTRY000000000000000001',
            slug: 'field-types-every-day',
            status: 'published',
            publishedAt: '2026-12-15T09:00:00Z',
            updatedAt: '2026-12-19T14:22:00Z',
            updatedLabel: 'Today 14:22',
            updatedBy: 'Theo Brennan',
            etag: 'aaaa1111bbbb2222cccc3333dddd4444',
            shortHash: 'b3:aaaa…4444',
            data: {
                title: 'Field types we use every day',
                summary: 'The six fields behind most of our blueprints.',
            },
            bodyMarkdown: 'Current published body.',
        },
        revisions: [
            {
                id: 12,
                number: 12,
                contentHash: 'aaaa1111bbbb2222cccc3333dddd4444',
                shortHash: 'b3:aaaa…4444',
                status: 'published',
                origin: 'human',
                authorName: 'Theo Brennan',
                authorInitials: 'TB',
                message: 'Published via Control Panel',
                isCurrent: true,
                createdAt: '2026-12-19T14:22:00Z',
                createdLabel: 'Today 14:22',
                createdRelative: '5m ago',
                slug: 'field-types-every-day',
                publishedAt: '2026-12-15T09:00:00Z',
                data: {
                    title: 'Field types we use every day',
                    summary: 'The six fields behind most of our blueprints.',
                },
                bodyMarkdown: 'Current published body.',
            },
            {
                id: 11,
                number: 11,
                contentHash: '9f4a000000000000000000000000c21e',
                shortHash: 'b3:9f4a…c21e',
                status: 'in_review',
                origin: 'mcp',
                authorName: 'Claude Agent',
                authorInitials: 'CA',
                message: 'Saved via MCP',
                isCurrent: false,
                createdAt: '2026-12-19T11:05:00Z',
                createdLabel: 'Today 11:05',
                createdRelative: '3h ago',
                slug: 'field-types-every-day',
                publishedAt: null,
                data: {
                    title: 'Field types we reach for daily',
                    summary: 'The five fields behind nearly all our blueprints.',
                },
                bodyMarkdown: 'Earlier agent draft body.',
            },
        ],
        totalSnapshots: 12,
        nextRevisionNumber: 13,
        autosave: {
            id: 7,
            entryId: '01JENTRY000000000000000001',
            baseEtag: 'aaaa1111bbbb2222cccc3333dddd4444',
            contentHash: '5555666677778888',
            updatedAt: '2026-12-19T14:25:00Z',
            updatedRelative: '28s ago',
            slug: 'field-types-every-day',
            status: 'published',
            publishedAt: '2026-12-15T09:00:00Z',
            blueprint: 'collections/articles/article',
            data: { title: 'Unsaved scratchpad title' },
            bodyMarkdown: 'Scratchpad.',
        },
        canEdit: true,
        canPublish: true,
        canRestore: true,
    };

    const bpFields: ResolvedFieldDef[] = [
        { handle: 'title', display: 'Title', type: 'text' },
        { handle: 'summary', display: 'Summary', type: 'textarea' },
    ];

    it('displays snapshot timeline, provisional auto-save bar, field diff, and 480px restore confirm dialog', async () => {
        const onRestored = vi.fn();
        const onAutosaveDiscarded = vi.fn();
        const fetchMock = vi.fn<typeof fetch>(async (input, init) => {
            const url = String(input);
            if (url.endsWith('/restore') && init?.method === 'POST') {
                return makeMockResponse({
                    ok: true,
                    id: sampleResponse.entryId,
                    etag: 'new-etag-13',
                    status: 'published',
                    publishedAt: '2026-12-15T09:00:00Z',
                    updatedAt: '2026-12-19T14:30:00Z',
                    updatedLabel: 'Saved · Just now',
                    updatedBy: 'Theo Brennan',
                    data: sampleResponse.revisions[1].data,
                    bodyMarkdown: sampleResponse.revisions[1].bodyMarkdown,
                    restoredFromRevisionId: 11,
                    restoredFromNumber: 11,
                    newRevisionId: 13,
                    newRevisionNumber: 13,
                    autosaveReplaced: true,
                    message: 'Restored Rev #11 and published as Rev #13.',
                });
            }
            if (url.endsWith('/autosave') && init?.method === 'DELETE') {
                return makeMockResponse({ ok: true, discarded: true });
            }
            return makeMockResponse(sampleResponse);
        });

        render(
            <RevisionsDrawer
                open
                onOpenChange={() => {}}
                entryId={sampleResponse.entryId}
                blueprintFields={bpFields}
                initialResponse={sampleResponse}
                fetchImpl={fetchMock}
                onRestored={onRestored}
                onAutosaveDiscarded={onAutosaveDiscarded}
            />,
        );

        // Header + snapshot count + provisional auto-save banner (`frame:gf41rk97bi`)
        expect(screen.getByText('12 snapshots')).toBeInTheDocument();
        expect(
            screen.getByText(/Provisional draft auto-saved 28s ago \(not yet published\)/),
        ).toBeInTheDocument();

        // AI Violet MCP badge on Rev #11 & single-line footer label + hash
        expect(screen.getByText('MCP')).toBeInTheDocument();
        expect(screen.getByText('Comparing #11 with current')).toBeInTheDocument();
        expect(screen.getByText('b3:9f4a…c21e')).toBeInTheDocument();

        // Switch between Side-by-side and Unified views
        fireEvent.click(screen.getByRole('button', { name: 'Unified' }));
        expect(document.querySelector('[data-view-mode="unified"]')).toBeInTheDocument();
        fireEvent.click(screen.getByRole('button', { name: 'Side-by-side' }));
        expect(document.querySelector('[data-view-mode="side-by-side"]')).toBeInTheDocument();

        // Click "Restore Revision #11" -> opens 480px Restore Confirmation Dialog (`frame:2pbre0d4qv`)
        fireEvent.click(screen.getByRole('button', { name: 'Restore Revision #11' }));

        const dialog = await screen.findByTestId('restore-confirm-dialog');
        expect(within(dialog).getByText('Restore Revision #11?')).toBeInTheDocument();
        expect(
            within(dialog).getByText('Goes live on fieldnotes.dev immediately'),
        ).toBeInTheDocument();
        expect(
            within(dialog).getByText('Replaces your auto-saved draft from 28s ago'),
        ).toBeInTheDocument();
        expect(
            within(dialog).getByText('This adds Rev #13, and Rev #12 stays in the list.'),
        ).toBeInTheDocument();

        // Confirm restore -> invokes restore endpoint and emits `onRestored`
        fireEvent.click(within(dialog).getByRole('button', { name: 'Restore and publish' }));

        await waitFor(() => {
            expect(onRestored).toHaveBeenCalledTimes(1);
        });
        expect(onRestored).toHaveBeenCalledWith(
            expect.objectContaining({
                restoredFromNumber: 11,
                newRevisionNumber: 13,
                autosaveReplaced: true,
            }),
        );
    });
});
