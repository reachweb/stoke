import * as React from 'react';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
    CLICK_TO_EDIT_STORAGE_KEY,
    LivePreviewPane,
    type PreviewSessionState,
} from '@/components/studio/LivePreviewPane';
import { TooltipProvider } from '@/components/ui/tooltip';
import {
    buildReferencedEntryIndex,
    computeOverlayGeometry,
    matchHrefToReferencedEntry,
    resolveBlockTarget,
    resolveFieldTarget,
} from '@/lib/previewClickToEdit';
import EntriesEdit from '@/pages/Entries/Edit';
import type { EntryEditorPayload, ResolvedBlueprintDef } from '@/types/blueprint';
import type { SharedPageProps } from '@/types/inertia';

const mockToast = vi.fn();
const mockToastSuccess = vi.fn();
const mockToastError = vi.fn();
const mockToastWarning = vi.fn();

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
        collections: [{ handle: 'articles', title: 'Articles', entryCount: 42 }],
        taxonomies: [{ handle: 'tags', title: 'Tags', termCount: 12 }],
        globals: [],
        navigationsCount: 2,
        assetsCount: 218,
        git: { enabled: true, branch: 'main', ahead: 2, syncedLabel: 'synced 2m ago' },
    },
    sites: [
        {
            handle: 'default',
            name: 'Fieldnotes Journal',
            locale: 'en',
            urlPrefix: '/',
            domain: 'fieldnotes.dev',
            monogram: 'FF',
            isDefault: true,
        },
    ],
    activeSite: {
        handle: 'default',
        name: 'Fieldnotes Journal',
        locale: 'en',
        urlPrefix: '/',
        domain: 'fieldnotes.dev',
        monogram: 'FF',
        isDefault: true,
    },
    flash: {},
    aiPendingCount: 3,
    errors: {},
};

vi.mock('sonner', () => ({
    toast: Object.assign((...args: unknown[]) => mockToast(...args), {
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
        preserveScroll,
        ...rest
    }: {
        href: string;
        children: React.ReactNode;
        preserveScroll?: boolean;
        [key: string]: unknown;
    }) => (
        <a href={href} data-preserve-scroll={preserveScroll ? 'true' : undefined} {...rest}>
            {children}
        </a>
    ),
    usePage: () => ({ props: sharedProps, flash: {} }),
    router: {
        visit: vi.fn(),
        post: vi.fn(),
        put: vi.fn(),
        delete: vi.fn(),
        reload: vi.fn(),
        on: () => () => {},
    },
}));

function makePreviewSession(overrides: Partial<PreviewSessionState> = {}): PreviewSessionState {
    return {
        token: '01JCTE00000000000000000001',
        previewUrl: '/cp/preview/01JCTE00000000000000000001',
        channel: 'cp.preview.01JCTE00000000000000000001',
        collection: 'articles',
        entryId: '01JART00000000000000000001',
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
        updatedAt: '2026-12-20T10:45:00Z',
        lastGoodAt: '2026-12-20T10:45:00Z',
        ...overrides,
    };
}

function mockElementRect(el: Element | null, rect: Partial<DOMRect>): void {
    if (!el) return;
    const left = rect.left ?? 0;
    const top = rect.top ?? 0;
    const width = rect.width ?? 200;
    const height = rect.height ?? 32;
    const full: DOMRect = {
        x: left,
        y: top,
        left,
        top,
        width,
        height,
        right: left + width,
        bottom: top + height,
        toJSON: () => ({}),
    };
    Object.defineProperty(el, 'getBoundingClientRect', {
        value: () => full,
        configurable: true,
    });
}

function attachPreviewIframeDocument(
    iframe: HTMLIFrameElement,
    html: string,
    rectsBySelector: Record<string, Partial<DOMRect>> = {},
): Document {
    const doc = new DOMParser().parseFromString(html, 'text/html');
    Object.defineProperty(doc, 'readyState', { value: 'complete', configurable: true });

    const listeners = new Map<string, Set<EventListenerOrEventListenerObject>>();
    const fakeWin = {
        innerWidth: 690,
        innerHeight: 820,
        scrollX: 0,
        scrollY: 0,
        scrollTo: vi.fn(),
        getComputedStyle: (el: Element) => ({
            display: el.tagName === 'SPAN' || el.tagName === 'A' ? 'inline' : 'block',
            paddingTop: el.tagName === 'ASIDE' ? '18px' : '0px',
            paddingLeft: el.tagName === 'ASIDE' ? '22px' : '0px',
        }),
        addEventListener: (type: string, fn: EventListenerOrEventListenerObject) => {
            if (!listeners.has(type)) listeners.set(type, new Set());
            listeners.get(type)!.add(fn);
        },
        removeEventListener: (type: string, fn: EventListenerOrEventListenerObject) => {
            listeners.get(type)?.delete(fn);
        },
    } as unknown as Window;

    for (const [selector, rect] of Object.entries(rectsBySelector)) {
        mockElementRect(doc.querySelector(selector), rect);
    }

    Object.defineProperty(iframe, 'clientWidth', { value: 690, configurable: true });
    Object.defineProperty(iframe, 'clientHeight', { value: 820, configurable: true });
    Object.defineProperty(iframe, 'contentDocument', { value: doc, configurable: true });
    Object.defineProperty(iframe, 'contentWindow', { value: fakeWin, configurable: true });

    fireEvent.load(iframe);
    return doc;
}

const SAMPLE_BLUEPRINT: ResolvedBlueprintDef = {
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
                { handle: 'title', display: 'Title', type: 'text', required: true },
                {
                    handle: 'body',
                    display: 'Body',
                    type: 'aesop',
                    blocks: [
                        {
                            handle: 'callout',
                            title: 'Callout',
                            icon: 'callout',
                            fields: [
                                { handle: 'heading', display: 'Heading', type: 'text' },
                                { handle: 'body', display: 'Body', type: 'textarea' },
                            ],
                        },
                    ],
                },
                {
                    handle: 'sections',
                    display: 'Page Sections',
                    type: 'replicator',
                    blocks: [
                        {
                            handle: 'hero',
                            title: 'Hero',
                            icon: 'hero',
                            fields: [{ handle: 'heading', display: 'Heading', type: 'text' }],
                        },
                        {
                            handle: 'callout',
                            title: 'Callout',
                            icon: 'callout',
                            fields: [{ handle: 'heading', display: 'Heading', type: 'text' }],
                        },
                    ],
                },
            ],
        },
        {
            key: 'seo',
            display: 'SEO',
            placement: 'main',
            fields: [
                {
                    handle: 'seo',
                    display: 'SEO Metadata',
                    type: 'group',
                    fields: [
                        { handle: 'meta_title', display: 'Meta Title', type: 'text' },
                        { handle: 'meta_description', display: 'Meta Description', type: 'textarea' },
                    ],
                },
            ],
        },
        {
            key: 'sidebar',
            display: 'Details',
            placement: 'sidebar',
            fields: [
                {
                    handle: 'author',
                    display: 'Author',
                    type: 'entries',
                    isMultiple: false,
                    config: { collections: ['authors'], display: 'card' },
                },
                {
                    handle: 'tags',
                    display: 'Tags',
                    type: 'terms',
                    isMultiple: true,
                    config: { taxonomies: ['tags'] },
                },
            ],
        },
    ],
};

function buildEditorPayload(): EntryEditorPayload {
    return {
        mode: 'edit',
        collection: {
            handle: 'articles',
            title: 'Articles',
            singularTitle: 'Article',
            route: '/articles/{slug}',
            dated: true,
            structured: false,
            sortDir: 'desc',
            contentDir: 'content/collections/articles',
            createUrl: '/cp/collections/articles/create',
            indexUrl: '/cp/collections/articles',
            bulkUrl: '/cp/collections/articles/bulk',
            blueprints: [{ key: SAMPLE_BLUEPRINT.key, handle: 'article', title: 'Article' }],
            sites: [{ handle: 'default', name: 'Fieldnotes Journal', locale: 'en', code: 'EN' }],
            permissions: {
                canCreate: true,
                canEdit: true,
                canPublish: true,
                canDelete: true,
            },
        },
        blueprint: SAMPLE_BLUEPRINT,
        jsonSchema: { type: 'object', properties: {} },
        entry: {
            id: '01JART00000000000000000001',
            collection: 'articles',
            blueprint: SAMPLE_BLUEPRINT.key,
            site: 'default',
            originId: null,
            slug: 'field-types-every-day',
            uri: '/articles/field-types-every-day',
            status: 'draft',
            publishedAt: '2026-12-15',
            updatedAt: '2026-12-20T10:40:00Z',
            updatedLabel: 'Saved 2m ago',
            updatedBy: 'Theo Brennan',
            sourcePath: 'content/collections/articles/field-types-every-day.md',
            etag: 'etag-1',
            data: {
                title: 'Field types we use every day',
                body: [
                    {
                        kind: 'prose',
                        node: {
                            type: 'paragraph',
                            content: [{ type: 'text', text: 'Opening paragraph.' }],
                        },
                    },
                    {
                        kind: 'set',
                        id: 'set_callout_1',
                        type: 'callout',
                        enabled: true,
                        values: {
                            heading: 'Start with fewer fields',
                            body: 'Add a field when an editor asks for it.',
                        },
                    },
                    {
                        kind: 'prose',
                        node: {
                            type: 'paragraph',
                            content: [{ type: 'text', text: 'Closing paragraph.' }],
                        },
                    },
                ],
                sections: [
                    {
                        id: 'rep_hero_1',
                        type: 'hero',
                        enabled: true,
                        heading: 'First Replicator Hero',
                    },
                    {
                        id: 'rep_callout_2',
                        type: 'callout',
                        enabled: true,
                        heading: 'Second Replicator Callout',
                    },
                ],
                seo: {
                    meta_title: 'Field types we use every day',
                    meta_description: 'Six core fields we use in Fieldnotes Journal.',
                },
                author: 'author_hugo',
                tags: ['blueprints', 'editorial'],
            },
            bodyMarkdown: '',
            backlinks: [],
        },
        locales: [
            {
                site: 'default',
                locale: 'en',
                code: 'EN',
                name: 'English',
                isOrigin: true,
                isCurrent: true,
                status: 'draft',
                entryId: '01JART00000000000000000001',
                editUrl: '/cp/collections/articles/entries/01JART00000000000000000001',
            },
            {
                site: 'fr',
                locale: 'fr',
                code: 'FR',
                name: 'Français',
                isOrigin: false,
                isCurrent: false,
                status: null,
                entryId: null,
                editUrl: null,
            },
        ],
        hydratedRelations: {
            entries: {
                author_hugo: {
                    id: 'author_hugo',
                    title: 'Hugo Martin',
                    subtitle: 'Staff Writer',
                    slug: 'hugo-martin',
                    collection: 'authors',
                    collectionTitle: 'Authors',
                    blueprint: 'author',
                    blueprintTitle: 'Author',
                    status: 'published',
                    initials: 'HM',
                    editUrl: '/cp/collections/authors/entries/author_hugo',
                    jsonUrl: '/cp/collections/authors/entries/author_hugo',
                },
            },
            terms: {
                blueprints: {
                    id: 't1',
                    slug: 'blueprints',
                    title: 'Blueprints',
                    taxonomy: 'tags',
                    taxonomyTitle: 'Tags',
                    entryCount: 4,
                },
                editorial: {
                    id: 't2',
                    slug: 'editorial',
                    title: 'Editorial',
                    taxonomy: 'tags',
                    taxonomyTitle: 'Tags',
                    entryCount: 9,
                },
            },
        },
        colorPresets: [],
        submitUrl: '/cp/collections/articles/entries/01JART00000000000000000001',
        deleteUrl: '/cp/collections/articles/entries/01JART00000000000000000001',
    };
}

beforeEach(() => {
    window.localStorage.clear();
    mockToast.mockClear();
    mockToastSuccess.mockClear();
    mockToastError.mockClear();
    mockToastWarning.mockClear();
    Object.defineProperty(window, 'innerWidth', { value: 1440, configurable: true });
});

afterEach(() => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
});

// ============================================================================
// 1. Pure Resolution & Smart Pill Placement Solver
// ============================================================================

describe('v0.2 Click-to-Edit Pure Target Resolution & Smart Pill Placement', () => {
    it('resolves system, main, nested group, and sidebar fields accurately', () => {
        expect(resolveFieldTarget(SAMPLE_BLUEPRINT, 'title')).toMatchObject({
            rhfPath: 'data.title',
            handle: 'title',
            label: 'Title',
            placement: 'main',
            sectionKey: 'main',
        });

        expect(resolveFieldTarget(SAMPLE_BLUEPRINT, 'seo.meta_title')).toMatchObject({
            rhfPath: 'data.seo.meta_title',
            handle: 'seo.meta_title',
            label: 'Meta Title',
            placement: 'main',
            sectionKey: 'seo',
        });

        expect(resolveFieldTarget(SAMPLE_BLUEPRINT, 'author')).toMatchObject({
            rhfPath: 'data.author',
            handle: 'author',
            label: 'Author',
            placement: 'sidebar',
        });

        expect(resolveFieldTarget(SAMPLE_BLUEPRINT, 'published_at')).toMatchObject({
            rhfPath: 'publishedAt',
            handle: 'published_at',
            label: 'Publish date',
            placement: 'inspector',
        });

        expect(resolveFieldTarget(SAMPLE_BLUEPRINT, 'slug')).toMatchObject({
            rhfPath: 'slug',
            handle: 'slug',
            label: 'Slug',
            placement: 'inspector',
        });
    });

    it('resolves Replicator and Aesop blocks with move/hide boundaries', () => {
        const data = buildEditorPayload().entry.data;

        const repFirst = resolveBlockTarget(SAMPLE_BLUEPRINT, data, 'rep_hero_1');
        expect(repFirst).toMatchObject({
            kind: 'replicator',
            blockTitle: 'Hero',
            index: 0,
            canMoveUp: false,
            canMoveDown: true,
        });

        const repSecond = resolveBlockTarget(SAMPLE_BLUEPRINT, data, 'rep_callout_2');
        expect(repSecond).toMatchObject({
            kind: 'replicator',
            blockTitle: 'Callout',
            index: 1,
            canMoveUp: true,
            canMoveDown: false,
        });

        const aesopSet = resolveBlockTarget(SAMPLE_BLUEPRINT, data, 'set_callout_1');
        expect(aesopSet).toMatchObject({
            kind: 'aesop',
            blockTitle: 'Callout',
            fieldPath: 'body',
            index: 1,
            canMoveUp: true,
            canMoveDown: true,
        });
    });

    it('docks top by default and flips below when top clips or overlaps an element above (frame:2w7gt43uej)', () => {
        // Clear space above headline -> docks top
        const headlineGeom = computeOverlayGeometry({
            targetRect: { left: 48, top: 100, width: 460, height: 44 },
            viewportWidth: 690,
            viewportHeight: 820,
            isBoxElement: false,
            obstacleRects: [],
        });
        expect(headlineGeom.visible).toBe(true);
        expect(headlineGeom.pill.side).toBe('top');

        // Byline "Hugo Martin" sitting 12px below <h1> -> flips below so headline is never covered
        const authorGeom = computeOverlayGeometry({
            targetRect: { left: 48, top: 156, width: 84, height: 18 },
            viewportWidth: 690,
            viewportHeight: 820,
            isBoxElement: false,
            obstacleRects: [{ left: 48, top: 100, width: 460, height: 44 }],
        });
        expect(authorGeom.visible).toBe(true);
        expect(authorGeom.pill.side).toBe('bottom');
        expect(authorGeom.pill.top).toBeGreaterThan(156 + 18);

        // Element near right edge clamps pill horizontally within preview viewport
        const clampedGeom = computeOverlayGeometry({
            targetRect: { left: 620, top: 200, width: 60, height: 24 },
            viewportWidth: 690,
            viewportHeight: 820,
            isBoxElement: false,
            pillWidth: 180,
        });
        expect(clampedGeom.pill.left).toBeLessThanOrEqual(690 - 180 - 4);
    });
});

// ============================================================================
// 2. LivePreviewPane Toolbar, Overlays, Flip-Below & No-Markers Notice
// ============================================================================

describe('v0.2 LivePreviewPane Click-to-Edit Overlays & Notice Strip', () => {
    it('persists Click to edit toggle in localStorage and responds to Cmd+Shift+E', async () => {
        const fetchMock = vi.fn<typeof fetch>(async () =>
            new Response(JSON.stringify(makePreviewSession()), {
                status: 200,
                headers: { 'Content-Type': 'application/json' },
            }),
        );

        render(
            <TooltipProvider>
                <LivePreviewPane
                    collection="articles"
                    entryId="01JART00000000000000000001"
                    site="default"
                    blueprint={SAMPLE_BLUEPRINT.key}
                    blueprintDef={SAMPLE_BLUEPRINT}
                    slug="field-types-every-day"
                    status="draft"
                    publishedAt={null}
                    data={buildEditorPayload().entry.data}
                    bodyMarkdown=""
                    isDirty
                    fetchImpl={fetchMock}
                    realtimeStatusOverride="connected"
                    pollIntervalMs={0}
                />
            </TooltipProvider>,
        );

        const toggle = await screen.findByTestId('preview-click-to-edit-toggle');
        expect(toggle).toHaveAttribute('aria-pressed', 'true');

        fireEvent.click(toggle);
        expect(toggle).toHaveAttribute('aria-pressed', 'false');
        expect(window.localStorage.getItem(CLICK_TO_EDIT_STORAGE_KEY)).toBe('false');

        // Cmd+Shift+E toggles it back ON
        fireEvent.keyDown(window, { key: 'E', metaKey: true, shiftKey: true });
        expect(toggle).toHaveAttribute('aria-pressed', 'true');
        expect(window.localStorage.getItem(CLICK_TO_EDIT_STORAGE_KEY)).toBe('true');
    });

    it('renders hover pill, selected block pill with quick actions, intercepts link clicks, and flips inline pill below', async () => {
        const fetchMock = vi.fn<typeof fetch>(async () =>
            new Response(JSON.stringify(makePreviewSession()), {
                status: 200,
                headers: { 'Content-Type': 'application/json' },
            }),
        );
        const onSelectTarget = vi.fn();
        const onBlockAction = vi.fn();

        const { rerender } = render(
            <TooltipProvider>
                <LivePreviewPane
                    collection="articles"
                    entryId="01JART00000000000000000001"
                    site="default"
                    blueprint={SAMPLE_BLUEPRINT.key}
                    blueprintDef={SAMPLE_BLUEPRINT}
                    slug="field-types-every-day"
                    status="draft"
                    publishedAt={null}
                    data={buildEditorPayload().entry.data}
                    bodyMarkdown=""
                    isDirty
                    selectedTarget={{
                        kind: 'block',
                        blockId: 'rep_callout_2',
                        blockType: 'callout',
                        blockField: 'sections',
                    }}
                    selectionOrigin="preview"
                    onSelectTarget={onSelectTarget}
                    onBlockAction={onBlockAction}
                    fetchImpl={fetchMock}
                    realtimeStatusOverride="connected"
                    pollIntervalMs={0}
                />
            </TooltipProvider>,
        );

        const iframe = (await screen.findByTitle('Live preview')) as HTMLIFrameElement;
        const doc = attachPreviewIframeDocument(
            iframe,
            `<!doctype html><html><body>
                <h1 data-stoke-field="title"><a href="/should-not-navigate">Field types we use every day</a></h1>
                <div class="by"><span data-stoke-field="author">Hugo Martin</span> · December 15, 2026</div>
                <aside data-stoke-block="rep_callout_2" data-stoke-block-type="callout" data-stoke-block-field="sections">
                    <h2>Start with fewer fields</h2>
                </aside>
            </body></html>`,
            {
                h1: { left: 48, top: 100, width: 460, height: 44 },
                'span[data-stoke-field="author"]': { left: 48, top: 156, width: 84, height: 18 },
                'aside[data-stoke-block="rep_callout_2"]': {
                    left: 48,
                    top: 340,
                    width: 520,
                    height: 112,
                },
            },
        );

        // Selected block renders dark Ink pill with Callout + block + ↑ ↓ EyeOff
        const selectedPill = await screen.findByRole('toolbar', { name: 'Callout block' });
        expect(selectedPill).toHaveTextContent('Callout');
        expect(selectedPill).toHaveTextContent('block');
        expect(within(selectedPill).getByRole('button', { name: 'Move up' })).not.toBeDisabled();
        expect(within(selectedPill).getByRole('button', { name: 'Move down' })).toBeDisabled();
        expect(within(selectedPill).getByRole('button', { name: 'Hide' })).not.toBeDisabled();

        // Clicking Move up invokes onBlockAction('move-up')
        fireEvent.click(within(selectedPill).getByRole('button', { name: 'Move up' }));
        expect(onBlockAction).toHaveBeenCalledWith(
            expect.objectContaining({ blockId: 'rep_callout_2', kind: 'replicator' }),
            'move-up',
        );

        // Hovering headline shows dashed hover outline + white pill with "Click to edit"
        const h1 = doc.querySelector('h1')!;
        act(() => {
            h1.dispatchEvent(new Event('pointermove', { bubbles: true }));
        });
        await waitFor(() => {
            const hoverPill = document.querySelector('[data-preview-overlay="hover-pill"]');
            expect(hoverPill).toBeInTheDocument();
            expect(hoverPill).toHaveTextContent('Title');
            expect(hoverPill).toHaveTextContent('title');
            expect(hoverPill).toHaveTextContent('Click to edit');
        });

        // Clicking an <a> inside [data-stoke-field="title"] prevents navigation and emits target
        const anchor = doc.querySelector('h1 a')!;
        const clickEvt = new MouseEvent('click', { bubbles: true, cancelable: true });
        act(() => {
            anchor.dispatchEvent(clickEvt);
        });
        expect(clickEvt.defaultPrevented).toBe(true);
        expect(onSelectTarget).toHaveBeenCalledWith(
            expect.objectContaining({ kind: 'field', fieldPath: 'title' }),
        );

        // Selecting Author right under <h1> flips the dark Ink pill BELOW (no block buttons)
        rerender(
            <TooltipProvider>
                <LivePreviewPane
                    collection="articles"
                    entryId="01JART00000000000000000001"
                    site="default"
                    blueprint={SAMPLE_BLUEPRINT.key}
                    blueprintDef={SAMPLE_BLUEPRINT}
                    slug="field-types-every-day"
                    status="draft"
                    publishedAt={null}
                    data={buildEditorPayload().entry.data}
                    bodyMarkdown=""
                    isDirty
                    selectedTarget={{ kind: 'field', fieldPath: 'author' }}
                    selectionOrigin="preview"
                    onSelectTarget={onSelectTarget}
                    onBlockAction={onBlockAction}
                    fetchImpl={fetchMock}
                    realtimeStatusOverride="connected"
                    pollIntervalMs={0}
                />
            </TooltipProvider>,
        );

        await waitFor(() => {
            const pill = document.querySelector('[data-preview-overlay="selected-pill"]');
            expect(pill).toBeInTheDocument();
            expect(pill).toHaveAttribute('data-pill-side', 'bottom');
            expect(pill).toHaveTextContent('Author');
            expect(pill).toHaveTextContent('author');
            expect(pill?.querySelector('button')).toBeNull();
        });
    });

    it('shows the two-line grey notice strip when template has zero markers, copies helper, and dismisses (frame:kbaanixo7t)', async () => {
        const writeTextSpy = vi.fn().mockResolvedValue(undefined);
        Object.defineProperty(navigator, 'clipboard', {
            value: { writeText: writeTextSpy },
            configurable: true,
        });

        const fetchMock = vi.fn<typeof fetch>(async () =>
            new Response(JSON.stringify(makePreviewSession()), {
                status: 200,
                headers: { 'Content-Type': 'application/json' },
            }),
        );

        render(
            <TooltipProvider>
                <LivePreviewPane
                    collection="articles"
                    entryId="01JART00000000000000000001"
                    site="default"
                    blueprint={SAMPLE_BLUEPRINT.key}
                    blueprintDef={SAMPLE_BLUEPRINT}
                    slug="field-types-every-day"
                    status="draft"
                    publishedAt={null}
                    data={buildEditorPayload().entry.data}
                    bodyMarkdown=""
                    isDirty
                    fetchImpl={fetchMock}
                    realtimeStatusOverride="connected"
                    pollIntervalMs={0}
                />
            </TooltipProvider>,
        );

        const iframe = (await screen.findByTitle('Live preview')) as HTMLIFrameElement;
        attachPreviewIframeDocument(
            iframe,
            `<!doctype html><html><body><h1>Plain uninstrumented template</h1></body></html>`,
        );

        const notice = await screen.findByTestId('preview-no-markers-notice');
        expect(notice).toHaveTextContent('No click-to-edit markers in this template yet.');
        expect(notice).toHaveTextContent(
            "Add {{ stoke_field('title') }} inside an element's tag, like <h1 …>.",
        );

        // Copy helper copies `{{ stoke_field('title') }}` with Sonner confirmation
        fireEvent.click(within(notice).getByRole('button', { name: 'Copy helper' }));
        await waitFor(() => {
            expect(writeTextSpy).toHaveBeenCalledWith("{{ stoke_field('title') }}");
            expect(mockToast).toHaveBeenCalled();
        });

        // Dismiss × hides the notice strip
        fireEvent.click(within(notice).getByRole('button', { name: 'Dismiss' }));
        expect(screen.queryByTestId('preview-no-markers-notice')).not.toBeInTheDocument();
    });
});

// ============================================================================
// 3. Full Entries/Edit Bidirectional Sync, Floating Details Sheet & Block Actions
// ============================================================================

describe('v0.2 Entries/Edit Click-to-Edit Sync, Details Sheet & Block Quick Actions', () => {
    it('jumps to main fields, cross-tab fields, inspector Details sheet (with Esc close), collapsed blocks, Replicator & Aesop quick actions, and syncs Editor -> Preview focus', async () => {
        const fetchMock = vi.fn<typeof fetch>(async (input) => {
            const url = String(input);
            if (url.includes('/cp/preview')) {
                return new Response(JSON.stringify(makePreviewSession()), {
                    status: 200,
                    headers: { 'Content-Type': 'application/json' },
                });
            }
            return new Response(JSON.stringify({ ok: true }), {
                status: 200,
                headers: { 'Content-Type': 'application/json' },
            });
        });
        vi.stubGlobal('fetch', fetchMock);

        render(
            <TooltipProvider>
                <EntriesEdit {...buildEditorPayload()} />
            </TooltipProvider>,
        );

        // Open Split Preview
        fireEvent.click(screen.getByRole('button', { name: /Preview/i }));
        const iframe = (await screen.findByTitle('Live preview')) as HTMLIFrameElement;

        const doc = attachPreviewIframeDocument(
            iframe,
            `<!doctype html><html><body>
                <h1 data-stoke-field="title">Field types we use every day</h1>
                <div class="by"><span data-stoke-field="author">Hugo Martin</span></div>
                <p data-stoke-field="seo.meta_title">SEO Title</p>
                <aside data-stoke-block="set_callout_1" data-stoke-block-type="callout" data-stoke-block-field="body">Aesop Callout</aside>
                <section data-stoke-block="rep_hero_1" data-stoke-block-type="hero" data-stoke-block-field="sections">Hero</section>
                <aside data-stoke-block="rep_callout_2" data-stoke-block-type="callout" data-stoke-block-field="sections">Replicator Callout</aside>
            </body></html>`,
            {
                h1: { left: 48, top: 80, width: 460, height: 44 },
                'span[data-stoke-field="author"]': { left: 48, top: 136, width: 84, height: 18 },
                'p[data-stoke-field="seo.meta_title"]': { left: 48, top: 180, width: 200, height: 20 },
                'aside[data-stoke-block="set_callout_1"]': {
                    left: 48,
                    top: 260,
                    width: 500,
                    height: 100,
                },
                'section[data-stoke-block="rep_hero_1"]': {
                    left: 48,
                    top: 390,
                    width: 500,
                    height: 90,
                },
                'aside[data-stoke-block="rep_callout_2"]': {
                    left: 48,
                    top: 500,
                    width: 500,
                    height: 90,
                },
            },
        );

        // 1. Verify both Replicator and Aesop cards carry `data-block-id`
        await waitFor(() => {
            expect(document.querySelector('[data-block-id="set_callout_1"]')).toBeInTheDocument();
        });
        expect(document.querySelector('[data-block-id="rep_hero_1"]')).toBeInTheDocument();
        expect(document.querySelector('[data-block-id="rep_callout_2"]')).toBeInTheDocument();

        // Collapse Replicator block #2, then click it in preview -> auto-expands + links with coral edge!
        const repCardBefore = document.querySelector('[data-block-id="rep_callout_2"]') as HTMLElement;
        fireEvent.click(within(repCardBefore).getByRole('button', { name: 'Collapse Callout' }));
        expect(repCardBefore.querySelector('[data-block-body]')).toBeNull();

        act(() => {
            doc.querySelector('aside[data-stoke-block="rep_callout_2"]')!.dispatchEvent(
                new MouseEvent('click', { bubbles: true, cancelable: true }),
            );
        });

        await waitFor(() => {
            const repCard = document.querySelector('[data-block-id="rep_callout_2"]');
            expect(repCard).toHaveAttribute('data-preview-linked', 'true');
            expect(repCard?.querySelector('[data-block-body]')).toBeInTheDocument();
        });

        // 2. Click Replicator quick action `Move up` from the selected preview pill -> reorders Replicator blocks!
        const repToolbar = await screen.findByRole('toolbar', { name: 'Callout block' });
        fireEvent.click(within(repToolbar).getByRole('button', { name: 'Move up' }));

        await waitFor(() => {
            const cards = Array.from(document.querySelectorAll('[data-replicator-id]')).map((el) =>
                el.getAttribute('data-replicator-id'),
            );
            expect(cards).toEqual(['rep_callout_2', 'rep_hero_1']);
        });

        // 3. Collapse Aesop inline set (`set_callout_1`), click in preview -> auto-expands, moves up via TipTap transaction, then hides (`EyeOff`)!
        const aesopCardBefore = document.querySelector('[data-block-id="set_callout_1"]') as HTMLElement;
        fireEvent.click(within(aesopCardBefore).getByRole('button', { name: 'Collapse Callout' }));
        expect(aesopCardBefore.querySelector('[data-block-body]')).toBeNull();

        act(() => {
            doc.querySelector('aside[data-stoke-block="set_callout_1"]')!.dispatchEvent(
                new MouseEvent('click', { bubbles: true, cancelable: true }),
            );
        });
        await waitFor(() => {
            const aesopCard = document.querySelector('[data-block-id="set_callout_1"]');
            expect(aesopCard).toHaveAttribute('data-preview-linked', 'true');
            expect(aesopCard?.querySelector('[data-block-body]')).toBeInTheDocument();
            expect(aesopCard).toHaveAttribute('data-aesop-index', '1');
        });

        const aesopToolbar = await screen.findByRole('toolbar', { name: 'Callout block' });
        fireEvent.click(within(aesopToolbar).getByRole('button', { name: 'Move up' }));
        await waitFor(() => {
            expect(document.querySelector('[data-block-id="set_callout_1"]')).toHaveAttribute(
                'data-aesop-index',
                '0',
            );
        });

        fireEvent.click(within(aesopToolbar).getByRole('button', { name: 'Hide' }));
        await waitFor(() => {
            expect(mockToast).toHaveBeenCalledWith('Hid Callout block.');
            // Set card switch reflects disabled (`aria-checked="false"`)
            const setCard = document.querySelector('[data-block-id="set_callout_1"]') as HTMLElement;
            const enabledSwitch = within(setCard).getByRole('switch', { name: 'Callout enabled' });
            expect(enabledSwitch).toHaveAttribute('aria-checked', 'false');
        });

        // 4. Click inspector field `Hugo Martin` (`data-stoke-field="author"`) -> opens floating 336px Details sheet (no backdrop blur), clears Callout link, links Author & closes on Esc (`frame:2w7gt43uej`)
        act(() => {
            doc.querySelector('span[data-stoke-field="author"]')!.dispatchEvent(
                new MouseEvent('click', { bubbles: true, cancelable: true }),
            );
        });

        const detailsSheet = await screen.findByTestId('split-preview-details-sheet');
        expect(detailsSheet).toHaveAttribute('role', 'dialog');
        expect(detailsSheet).toHaveAttribute('aria-modal', 'false');
        expect(within(detailsSheet).getByText('Details')).toBeInTheDocument();
        expect(within(detailsSheet).getByText('Esc')).toBeInTheDocument();
        expect(within(detailsSheet).getByText('Hugo Martin')).toBeInTheDocument();
        expect(within(detailsSheet).getByText('Localizations')).toBeInTheDocument();

        // No dimmed backdrop scrim rendered behind Details sheet
        expect(document.querySelector('[data-slot="sheet-overlay"]')).toBeNull();

        // Callout lost its coral edge; Author field gained `data-preview-linked="true"`
        expect(document.querySelector('[data-block-id="set_callout_1"]')).not.toHaveAttribute(
            'data-preview-linked',
            'true',
        );
        expect(
            detailsSheet.querySelector('[data-field-path="data.author"]'),
        ).toHaveAttribute('data-preview-linked', 'true');

        // Pressing Esc while an alertdialog is open must NOT close the underlying Details sheet
        const fakeAlertDialog = document.createElement('div');
        fakeAlertDialog.setAttribute('role', 'alertdialog');
        document.body.appendChild(fakeAlertDialog);
        fireEvent.keyDown(window, { key: 'Escape' });
        expect(screen.getByTestId('split-preview-details-sheet')).toBeInTheDocument();
        document.body.removeChild(fakeAlertDialog);

        // Pressing Esc once the alertdialog is gone closes the floating Details sheet cleanly
        fireEvent.keyDown(window, { key: 'Escape' });
        await waitFor(() => {
            expect(screen.queryByTestId('split-preview-details-sheet')).not.toBeInTheDocument();
        });

        // 5. Click cross-tab field (`seo.meta_title`) -> switches automatically to SEO tab!
        act(() => {
            doc.querySelector('p[data-stoke-field="seo.meta_title"]')!.dispatchEvent(
                new MouseEvent('click', { bubbles: true, cancelable: true }),
            );
        });

        await waitFor(() => {
            const seoTab = screen.getByRole('tab', { name: /SEO/i });
            expect(seoTab).toHaveAttribute('aria-selected', 'true');
            expect(
                document.querySelector('[data-field-path="data.seo.meta_title"]'),
            ).toHaveAttribute('data-preview-linked', 'true');
        });

        // 6. Editor -> Preview focus sync: switch back to Content and focus the Title input -> preview selects Title!
        fireEvent.click(screen.getByRole('tab', { name: /Content/i }));
        // Wait past the 300ms programmatic focus suppression window
        await new Promise((resolve) => setTimeout(resolve, 320));
        const titleInput = screen.getByLabelText('Title');
        fireEvent.focus(titleInput);

        await waitFor(() => {
            const selectedPill = document.querySelector('[data-preview-overlay="selected-pill"]');
            expect(selectedPill).toBeInTheDocument();
            expect(selectedPill).toHaveTextContent('Title');
            expect(selectedPill).toHaveTextContent('title');
        });
    }, 20_000); // Six editor flows in one test: close to the default 5s even on an idle machine.

    it('keeps iframe listeners attached across morphs, guards unannotated links, and reports clipboard failures honestly', async () => {
        const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
            const url = String(input);
            if (url.endsWith('/cp/preview/session')) {
                return new Response(JSON.stringify(makePreviewSession()), {
                    status: 200,
                    headers: { 'Content-Type': 'application/json' },
                });
            }
            if (init?.method === 'POST') {
                return new Response(
                    JSON.stringify(makePreviewSession({ version: 2, lastGoodVersion: 2 })),
                    {
                        status: 200,
                        headers: { 'Content-Type': 'application/json' },
                    },
                );
            }
            return new Response(
                '<!doctype html><html><body><nav><a href="/articles">Articles</a></nav><h1 data-stoke-field="title">Updated</h1></body></html>',
                {
                    status: 200,
                    headers: { 'Content-Type': 'text/html' },
                },
            );
        });

        const onSelectTarget = vi.fn();
        render(
            <TooltipProvider>
                <LivePreviewPane
                    collection="articles"
                    entryId="01JART00000000000000000001"
                    site="default"
                    blueprint="collections/articles/article"
                    blueprintDef={SAMPLE_BLUEPRINT}
                    slug="field-types-every-day"
                    status="draft"
                    publishedAt="2026-12-15T09:00:00Z"
                    originId={null}
                    data={{ title: 'Field types we use every day' }}
                    bodyMarkdown=""
                    isDirty={false}
                    fallbackUri="/articles/field-types-every-day"
                    fetchImpl={fetchMock as unknown as typeof fetch}
                    realtimeStatusOverride="connected"
                    onSelectTarget={onSelectTarget}
                />
            </TooltipProvider>,
        );

        const iframe = (await screen.findByTitle('Live preview')) as HTMLIFrameElement;
        const doc = attachPreviewIframeDocument(
            iframe,
            '<!doctype html><html><body><nav><a id="nav-link" href="/articles">Articles</a></nav><h1 data-stoke-field="title">Field types</h1></body></html>',
            {
                'h1[data-stoke-field="title"]': { left: 48, top: 72, width: 320, height: 42 },
            },
        );

        // Spy on iframe document listener registration: an in-place Idiomorph morph must NOT tear down listeners!
        const addSpy = vi.spyOn(doc, 'addEventListener');
        const removeSpy = vi.spyOn(doc, 'removeEventListener');

        fireEvent.click(screen.getByRole('button', { name: 'Refresh preview' }));
        await waitFor(() => {
            expect(doc.querySelector('h1')?.textContent).toBe('Updated');
        });
        expect(addSpy).not.toHaveBeenCalled();
        expect(removeSpy).not.toHaveBeenCalled();

        // Unannotated link click is prevented while Click to edit is ON, whereas Cmd+Click passes through.
        const navLink = doc.querySelector('nav a')!;
        const normalClick = new MouseEvent('click', { bubbles: true, cancelable: true, button: 0 });
        act(() => {
            navLink.dispatchEvent(normalClick);
        });
        expect(normalClick.defaultPrevented).toBe(true);

        const cmdClick = new MouseEvent('click', {
            bubbles: true,
            cancelable: true,
            button: 0,
            metaKey: true,
        });
        act(() => {
            navLink.dispatchEvent(cmdClick);
        });
        expect(cmdClick.defaultPrevented).toBe(false);

        // Verify empty-markers Copy helper falls back honestly when navigator.clipboard is unavailable.
        const origClipboard = Object.getOwnPropertyDescriptor(navigator, 'clipboard');
        const origExecCommand = document.execCommand;
        Object.defineProperty(navigator, 'clipboard', { value: undefined, configurable: true });
        document.execCommand = vi.fn(() => false);
        try {
            attachPreviewIframeDocument(iframe, '<article><h1>No markers</h1></article>', {});
            const copyBtn = await screen.findByRole('button', { name: 'Copy helper' });
            fireEvent.click(copyBtn);
            await waitFor(() => {
                expect(mockToastError).toHaveBeenCalledWith('Could not copy template helper.');
            });
            expect(mockToast).not.toHaveBeenCalledWith(
                expect.stringContaining("Copied {{ stoke_field('title') }}"),
            );
        } finally {
            document.execCommand = origExecCommand;
            if (origClipboard) {
                Object.defineProperty(navigator, 'clipboard', origClipboard);
            }
        }
    });

    it('supports Live Preview click-through to entries from collection() loops and stoke_entry() markers', async () => {
        const gameChess = {
            id: '01JGAME0000000000000000001',
            collection: 'games',
            collectionTitle: 'Games',
            blueprintTitle: 'Game',
            title: 'Chess Master',
            site: 'en',
            status: 'published',
            uri: '/en/games/chess',
            localUri: '/games/chess',
            publicUrl: 'https://example.com/en/games/chess',
            editUrl: '/cp/collections/games/entries/01JGAME0000000000000000001',
            jsonUrl: '/cp/collections/games/entries/01JGAME0000000000000000001',
            canEdit: true,
        };
        const gameGo = {
            id: '01JGAME0000000000000000002',
            collection: 'games',
            collectionTitle: 'Games',
            blueprintTitle: 'Game',
            title: 'Go Classic',
            site: 'en',
            status: 'published',
            uri: null,
            localUri: null,
            publicUrl: null,
            editUrl: '/cp/collections/games/entries/01JGAME0000000000000000002',
            jsonUrl: '/cp/collections/games/entries/01JGAME0000000000000000002',
            canEdit: false,
        };

        let postCount = 0;
        const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
            const url = typeof input === 'string' ? input : input.toString();
            if (url.endsWith('/cp/preview/session')) {
                return new Response(
                    JSON.stringify({
                        ...makePreviewSession({ version: 1, lastGoodVersion: 1 }),
                        referencedEntries: [gameChess, gameGo],
                    }),
                    { status: 200, headers: { 'Content-Type': 'application/json' } },
                );
            }
            if (init?.method === 'POST') {
                postCount += 1;
                return new Response(
                    JSON.stringify({
                        ...makePreviewSession({ version: 1 + postCount, lastGoodVersion: 1 + postCount }),
                        referencedEntries: [gameChess, gameGo],
                    }),
                    { status: 200, headers: { 'Content-Type': 'application/json' } },
                );
            }
            return new Response(
                '<!doctype html><html><body><section><a href="/en/games/chess">Chess Master Updated</a></section></body></html>',
                { status: 200, headers: { 'Content-Type': 'text/html' } },
            );
        });

        const onSelectTarget = vi.fn();
        const onSelectEntry = vi.fn();
        const { rerender } = render(
            <TooltipProvider>
                <LivePreviewPane
                    collection="home"
                    entryId="01JHOME0000000000000000001"
                    site="en"
                    blueprint="collections/home/home"
                    blueprintDef={SAMPLE_BLUEPRINT}
                    slug="home"
                    status="published"
                    publishedAt="2026-12-15T09:00:00Z"
                    originId={null}
                    data={{ title: 'Home' }}
                    bodyMarkdown=""
                    isDirty={false}
                    fallbackUri="/en"
                    fetchImpl={fetchMock as unknown as typeof fetch}
                    realtimeStatusOverride="connected"
                    onSelectTarget={onSelectTarget}
                    onSelectEntry={onSelectEntry}
                    refreshTrigger={0}
                />
            </TooltipProvider>,
        );

        const iframe = (await screen.findByTitle('Live preview')) as HTMLIFrameElement;
        const doc = attachPreviewIframeDocument(
            iframe,
            `<!doctype html><html><body>
                <nav><a id="nav-chess" href="/en/games/chess">Nav Chess</a></nav>
                <div data-stoke-field="body"><a id="prose-chess" href="/en/games/chess">Prose link</a></div>
                <section id="collection-loop">
                    <a id="loop-chess" href="/en/games/chess">Chess Master</a>
                    <a id="abs-chess" href="https://example.com/en/games/chess/">Absolute Chess</a>
                    <a id="ext-chess" href="https://evil.test/en/games/chess">External link</a>
                    <article id="card-go" data-stoke-entry="${gameGo.id}" data-stoke-entry-collection="games">Go Classic</article>
                    <article id="card-unauth" data-stoke-entry="unauthorized_id" data-stoke-entry-collection="secret">Secret</article>
                </section>
            </body></html>`,
            {
                '#nav-chess': { left: 10, top: 10, width: 80, height: 20 },
                'div[data-stoke-field="body"]': { left: 10, top: 40, width: 300, height: 40 },
                '#prose-chess': { left: 20, top: 48, width: 80, height: 18 },
                '#loop-chess': { left: 10, top: 110, width: 140, height: 24 },
                '#abs-chess': { left: 10, top: 150, width: 140, height: 24 },
                '#ext-chess': { left: 10, top: 190, width: 140, height: 24 },
                '#card-go': { left: 10, top: 230, width: 220, height: 64 },
                '#card-unauth': { left: 10, top: 310, width: 220, height: 64 },
            },
        );

        // 1. Hovering an uninstrumented `<a href="/en/games/chess">` from `collection('games')` shows the entry pill.
        act(() => {
            doc.querySelector('#loop-chess')!.dispatchEvent(
                new Event('pointermove', { bubbles: true }),
            );
        });
        await waitFor(() => {
            const pill = document.querySelector('[data-preview-overlay="hover-pill"]');
            expect(pill?.textContent).toContain('Chess Master');
            expect(pill?.textContent).toContain('games');
            expect(pill?.textContent).toContain('Click to edit');
        });

        // 2. Clicking the `collection()` entry link invokes `onSelectEntry` and prevents navigation.
        const loopClick = new MouseEvent('click', { bubbles: true, cancelable: true, button: 0 });
        act(() => {
            doc.querySelector('#loop-chess')!.dispatchEvent(loopClick);
        });
        expect(loopClick.defaultPrevented).toBe(true);
        expect(onSelectEntry).toHaveBeenCalledWith(gameChess);
        expect(onSelectTarget).not.toHaveBeenCalled();

        // 3. Absolute URL matching the configured site `publicUrl` works, while an external domain does NOT.
        onSelectEntry.mockClear();
        act(() => {
            doc.querySelector('#abs-chess')!.dispatchEvent(
                new MouseEvent('click', { bubbles: true, cancelable: true, button: 0 }),
            );
        });
        expect(onSelectEntry).toHaveBeenCalledWith(gameChess);

        onSelectEntry.mockClear();
        act(() => {
            doc.querySelector('#ext-chess')!.dispatchEvent(
                new MouseEvent('click', { bubbles: true, cancelable: true, button: 0 }),
            );
        });
        expect(onSelectEntry).not.toHaveBeenCalled();

        // 4. Explicit `data-stoke-entry` card works for unrouted entries and shows "Click to view" when `canEdit === false`.
        act(() => {
            doc.querySelector('#card-go')!.dispatchEvent(
                new Event('pointermove', { bubbles: true }),
            );
        });
        await waitFor(() => {
            const pill = document.querySelector('[data-preview-overlay="hover-pill"]');
            expect(pill?.textContent).toContain('Go Classic');
            expect(pill?.textContent).toContain('Click to view');
        });
        onSelectEntry.mockClear();
        act(() => {
            doc.querySelector('#card-go')!.dispatchEvent(
                new MouseEvent('click', { bubbles: true, cancelable: true, button: 0 }),
            );
        });
        expect(onSelectEntry).toHaveBeenCalledWith(gameGo);

        // 5. Unauthorized `data-stoke-entry` (not in server-verified `referencedEntries`) fails closed.
        onSelectEntry.mockClear();
        act(() => {
            doc.querySelector('#card-unauth')!.dispatchEvent(
                new MouseEvent('click', { bubbles: true, cancelable: true, button: 0 }),
            );
        });
        expect(onSelectEntry).not.toHaveBeenCalled();

        // 6. Prose link inside `[data-stoke-field="body"]` still selects the `body` field instead of hijacking.
        onSelectEntry.mockClear();
        onSelectTarget.mockClear();
        act(() => {
            doc.querySelector('#prose-chess')!.dispatchEvent(
                new MouseEvent('click', { bubbles: true, cancelable: true, button: 0 }),
            );
        });
        expect(onSelectEntry).not.toHaveBeenCalled();
        expect(onSelectTarget).toHaveBeenCalledWith({
            kind: 'field',
            fieldPath: 'body',
            labelOverride: null,
        });

        // 7. `<nav>` link matching a referenced entry does not hijack site navigation.
        onSelectEntry.mockClear();
        act(() => {
            doc.querySelector('#nav-chess')!.dispatchEvent(
                new MouseEvent('click', { bubbles: true, cancelable: true, button: 0 }),
            );
        });
        expect(onSelectEntry).not.toHaveBeenCalled();

        // 8. A page with ONLY `collection()` links and zero `data-stoke-field` markers still activates overlays (no empty-markers banner).
        attachPreviewIframeDocument(
            iframe,
            '<!doctype html><html><body><section><a id="only-loop" href="/en/games/chess">Chess Master</a></section></body></html>',
            { '#only-loop': { left: 10, top: 40, width: 140, height: 24 } },
        );
        expect(screen.queryByTestId('preview-no-markers-notice')).toBeNull();

        // 9. Bumping `refreshTrigger` (after saving a slideout entry) pushes a fresh preview render.
        rerender(
            <TooltipProvider>
                <LivePreviewPane
                    collection="home"
                    entryId="01JHOME0000000000000000001"
                    site="en"
                    blueprint="collections/home/home"
                    blueprintDef={SAMPLE_BLUEPRINT}
                    slug="home"
                    status="published"
                    publishedAt="2026-12-15T09:00:00Z"
                    originId={null}
                    data={{ title: 'Home' }}
                    bodyMarkdown=""
                    isDirty={false}
                    fallbackUri="/en"
                    fetchImpl={fetchMock as unknown as typeof fetch}
                    realtimeStatusOverride="connected"
                    onSelectTarget={onSelectTarget}
                    onSelectEntry={onSelectEntry}
                    refreshTrigger={1}
                />
            </TooltipProvider>,
        );
        await waitFor(() => {
            expect(postCount).toBe(1);
        });
    });

    it('rejects query-only/bare-relative hrefs, normalizes UTF-8 percent encoding, and handles cross-realm iframe elements', () => {
        const homeEntry = {
            id: '01JHOME0000000000000000001',
            collection: 'pages',
            collectionTitle: 'Pages',
            blueprintTitle: 'Page',
            title: 'Home',
            site: 'el',
            status: 'published',
            uri: '/',
            localUri: '/',
            publicUrl: 'https://example.com/',
            editUrl: '/cp/collections/pages/entries/01JHOME0000000000000000001',
            jsonUrl: '/cp/collections/pages/entries/01JHOME0000000000000000001',
            canEdit: true,
        };
        const greekGame = {
            id: '01JGAME0000000000000000009',
            collection: 'games',
            collectionTitle: 'Games',
            blueprintTitle: 'Game',
            title: 'Σκάκι',
            site: 'el',
            status: 'published',
            uri: '/games/σκάκι',
            localUri: '/games/σκάκι',
            publicUrl: 'https://example.com/games/σκάκι',
            editUrl: '/cp/collections/games/entries/01JGAME0000000000000000009',
            jsonUrl: '/cp/collections/games/entries/01JGAME0000000000000000009',
            canEdit: true,
        };
        const index = buildReferencedEntryIndex([homeEntry, greekGame]);

        // Query-only pagination/filter links and bare relative paths must NOT hijack to `/`.
        expect(matchHrefToReferencedEntry('?page=2', 'http://localhost:8080', index)).toBeNull();
        expect(matchHrefToReferencedEntry('?sort=asc#top', 'http://localhost:8080', index)).toBeNull();
        expect(matchHrefToReferencedEntry('chess', 'http://localhost:8080', index)).toBeNull();
        expect(matchHrefToReferencedEntry('#section', 'http://localhost:8080', index)).toBeNull();

        // Explicit root path `/` still matches the homepage entry.
        expect(matchHrefToReferencedEntry('/', 'http://localhost:8080', index)).toEqual(homeEntry);

        // Both raw UTF-8 and percent-encoded paths match UTF-8 entry URIs.
        expect(matchHrefToReferencedEntry('/games/σκάκι', 'http://localhost:8080', index)).toEqual(
            greekGame,
        );
        expect(
            matchHrefToReferencedEntry(
                '/games/%CF%83%CE%BA%CE%AC%CE%BA%CE%B9',
                'http://localhost:8080',
                index,
            ),
        ).toEqual(greekGame);
        expect(
            matchHrefToReferencedEntry(
                'https://example.com/games/%CF%83%CE%BA%CE%AC%CE%BA%CE%B9/',
                'http://localhost:8080',
                index,
            ),
        ).toEqual(greekGame);
    });

    it('handles cross-realm iframe elements (where instanceof window.HTMLElement is false) and disables entry markers when onSelectEntry is omitted', async () => {
        const gameChess = {
            id: '01JGAME0000000000000000001',
            collection: 'games',
            collectionTitle: 'Games',
            blueprintTitle: 'Game',
            title: 'Chess Master',
            site: 'en',
            status: 'published',
            uri: '/en/games/chess',
            localUri: '/games/chess',
            publicUrl: 'https://example.com/en/games/chess',
            editUrl: '/cp/collections/games/entries/01JGAME0000000000000000001',
            jsonUrl: '/cp/collections/games/entries/01JGAME0000000000000000001',
            canEdit: true,
        };
        const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
            const url = typeof input === 'string' ? input : input.toString();
            if (url.endsWith('/cp/preview/session')) {
                return new Response(
                    JSON.stringify({
                        ...makePreviewSession({ version: 1, lastGoodVersion: 1 }),
                        referencedEntries: [gameChess],
                    }),
                    { status: 200, headers: { 'Content-Type': 'application/json' } },
                );
            }
            return new Response('<!doctype html><html><body></body></html>', {
                status: 200,
                headers: { 'Content-Type': 'text/html' },
            });
        });

        // 1. Cross-realm elements (SVGElement / foreign iframe prototype failing `instanceof HTMLElement`).
        const onSelectTarget = vi.fn();
        const onSelectEntry = vi.fn();
        const { unmount } = render(
            <TooltipProvider>
                <LivePreviewPane
                    collection="home"
                    entryId="01JHOME0000000000000000001"
                    site="en"
                    blueprint="collections/home/home"
                    blueprintDef={SAMPLE_BLUEPRINT}
                    slug="home"
                    status="published"
                    publishedAt="2026-12-15T09:00:00Z"
                    originId={null}
                    data={{ title: 'Home' }}
                    bodyMarkdown=""
                    isDirty={false}
                    fallbackUri="/en"
                    fetchImpl={fetchMock as unknown as typeof fetch}
                    realtimeStatusOverride="connected"
                    onSelectTarget={onSelectTarget}
                    onSelectEntry={onSelectEntry}
                />
            </TooltipProvider>,
        );

        const iframe = (await screen.findByTitle('Live preview')) as HTMLIFrameElement;
        const doc = attachPreviewIframeDocument(
            iframe,
            `<!doctype html><html><body>
                <svg id="svg-logo" data-stoke-field="title"><rect width="20" height="20" /></svg>
                <a id="foreign-link" href="/en/games/chess">Chess Master</a>
            </body></html>`,
            {
                '#svg-logo': { left: 10, top: 10, width: 40, height: 40 },
                '#foreign-link': { left: 10, top: 70, width: 120, height: 24 },
            },
        );

        // SVGElement is never `instanceof HTMLElement`, mimicking cross-realm iframe elements.
        const svgEl = doc.querySelector('#svg-logo')!;
        expect(svgEl instanceof HTMLElement).toBe(false);
        act(() => {
            svgEl.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true, button: 0 }));
        });
        expect(onSelectTarget).toHaveBeenCalledWith({
            kind: 'field',
            fieldPath: 'title',
            labelOverride: null,
        });

        // Simulate a foreign-realm `<a>` whose `Symbol.hasInstance` check against `HTMLElement` returns false.
        const anchorEl = doc.querySelector('#foreign-link')!;
        const foreignProto = Object.create(Element.prototype);
        Object.setPrototypeOf(anchorEl, foreignProto);
        expect(anchorEl instanceof HTMLElement).toBe(false);
        act(() => {
            anchorEl.dispatchEvent(
                new MouseEvent('click', { bubbles: true, cancelable: true, button: 0 }),
            );
        });
        expect(onSelectEntry).toHaveBeenCalledWith(gameChess);
        unmount();

        // 2. When `onSelectEntry` is omitted, entry links/markers are ignored and do not leak to `onSelectTarget`.
        const onSelectTargetOnly = vi.fn();
        render(
            <TooltipProvider>
                <LivePreviewPane
                    collection="home"
                    entryId="01JHOME0000000000000000001"
                    site="en"
                    blueprint="collections/home/home"
                    blueprintDef={SAMPLE_BLUEPRINT}
                    slug="home"
                    status="published"
                    publishedAt="2026-12-15T09:00:00Z"
                    originId={null}
                    data={{ title: 'Home' }}
                    bodyMarkdown=""
                    isDirty={false}
                    fallbackUri="/en"
                    fetchImpl={fetchMock as unknown as typeof fetch}
                    realtimeStatusOverride="connected"
                    onSelectTarget={onSelectTargetOnly}
                />
            </TooltipProvider>,
        );
        const iframe2 = (await screen.findByTitle('Live preview')) as HTMLIFrameElement;
        const doc2 = attachPreviewIframeDocument(
            iframe2,
            `<!doctype html><html><body><article id="card" data-stoke-entry="${gameChess.id}"><a id="link" href="/en/games/chess">Chess</a></article></body></html>`,
            {
                '#card': { left: 10, top: 20, width: 200, height: 40 },
                '#link': { left: 10, top: 20, width: 100, height: 20 },
            },
        );
        await waitFor(() => {
            expect(screen.getByTestId('preview-no-markers-notice')).toBeInTheDocument();
        });
        act(() => {
            doc2.querySelector('#link')!.dispatchEvent(
                new MouseEvent('click', { bubbles: true, cancelable: true, button: 0 }),
            );
        });
        expect(onSelectTargetOnly).not.toHaveBeenCalled();
    });
});
