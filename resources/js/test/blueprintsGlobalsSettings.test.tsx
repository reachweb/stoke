import * as React from 'react';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { TooltipProvider } from '@/components/ui/tooltip';
import BlueprintEditPage from '@/pages/Blueprints/Edit';
import BlueprintsIndexPage from '@/pages/Blueprints/Index';
import GlobalsEditPage from '@/pages/Globals/Edit';
import SettingsIndexPage from '@/pages/Settings/Index';
import type { SharedPageProps } from '@/types/inertia';
import type {
    BlueprintEditPayload,
    BlueprintsIndexPayload,
    GlobalsEditPayload,
    SettingsIndexPayload,
} from '@/types/schemaBuilder';

let mockPageProps: Record<string, unknown> = {};

vi.mock('sonner', () => ({
    toast: Object.assign(vi.fn(), {
        success: vi.fn(),
        error: vi.fn(),
        warning: vi.fn(),
    }),
}));

const mockRouter = vi.hoisted(() => ({
    get: vi.fn(),
    post: vi.fn(),
    visit: vi.fn(),
    reload: vi.fn(),
    on: vi.fn(() => () => {}),
}));

vi.mock('@inertiajs/react', () => ({
    Head: ({ title }: { title?: string }) => <title>{title}</title>,
    Link: ({
        href,
        children,
        preserveScroll,
        ...rest
    }: React.AnchorHTMLAttributes<HTMLAnchorElement> & {
        href: string;
        preserveScroll?: boolean;
    }) => (
        <a
            href={href}
            data-preserve-scroll={preserveScroll ? 'true' : undefined}
            {...rest}
        >
            {children}
        </a>
    ),
    router: mockRouter,
    usePage: () => ({ props: mockPageProps }),
}));

const sharedBase: SharedPageProps = {
    brand: {
        name: 'Fieldnotes Studio',
        accentHex: '#1B1B1F',
        cpPrefix: '/cp',
    },
    auth: {
        user: {
            id: 1,
            name: 'Theo Brennan',
            email: 'theo@fieldnotes.dev',
            initials: 'TB',
            isSuperAdmin: true,
            roles: ['Admin'],
            primaryRole: 'Admin',
            permissions: ['*'],
        },
    },
    nav: {
        collections: [
            {
                handle: 'articles',
                title: 'Articles',
                entryCount: 12,
                routePattern: '/articles/{slug}',
            },
        ],
        taxonomies: [],
        globals: [{ handle: 'site', title: 'Site Settings' }],
        navigationsCount: 1,
        assetsCount: 18,
        git: { enabled: false, branch: 'main', ahead: 0, syncedLabel: 'local files' },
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
    errors: {},
    aiPendingCount: 0,
};

describe('Blueprints Index & Visual Builder (T4.11)', () => {
    const originalFetch = globalThis.fetch;

    afterEach(() => {
        globalThis.fetch = originalFetch;
    });

    it('renders Blueprints, Fieldsets, and Global Blocks and filters by search/kind', () => {
        const indexPayload: BlueprintsIndexPayload = {
            blueprints: [
                {
                    key: 'collections/articles/article',
                    handle: 'article',
                    namespace: 'collections/articles',
                    category: 'collection',
                    groupLabel: 'Collection · Articles',
                    title: 'Article',
                    fieldCount: 6,
                    sectionCount: 2,
                    importCount: 1,
                    entryCount: 12,
                    sourcePath: 'blueprints/collections/articles/article.yaml',
                    editUrl: '/cp/blueprints/collections/articles/article',
                },
            ],
            fieldsets: [
                {
                    key: 'fieldsets/seo',
                    kind: 'fieldset',
                    handle: 'seo',
                    title: 'SEO Metadata',
                    fieldCount: 3,
                    usedByCount: 2,
                    sourcePath: 'fieldsets/seo.yaml',
                    editUrl: '/cp/blueprints/fieldsets/seo',
                },
            ],
            blocks: [
                {
                    key: 'blocks/callout',
                    kind: 'block',
                    handle: 'callout',
                    title: 'Callout',
                    fieldCount: 2,
                    usedByCount: 1,
                    sourcePath: 'blocks/callout.yaml',
                    editUrl: '/cp/blueprints/blocks/callout',
                },
            ],
            namespaces: [
                {
                    value: 'collections/articles',
                    label: 'Collection · Articles',
                    category: 'collection',
                },
            ],
            filters: { q: '', kind: 'all' },
            counts: { blueprints: 1, fieldsets: 1, blocks: 1, total: 3 },
            createUrl: '/cp/blueprints',
        };
        mockPageProps = { ...sharedBase, ...indexPayload };

        render(
            <TooltipProvider>
                <BlueprintsIndexPage />
            </TooltipProvider>,
        );

        expect(screen.getByText('Article')).toBeInTheDocument();
        expect(screen.getByText('SEO Metadata')).toBeInTheDocument();
        expect(screen.getByText('Callout')).toBeInTheDocument();

        fireEvent.click(screen.getByRole('button', { name: 'Blocks' }));
        expect(screen.getByText('Callout')).toBeInTheDocument();
        expect(screen.queryByText('Article')).not.toBeInTheDocument();
    });

    it('adds a field from the 20-fieldtype library, imports a fieldset, previews YAML & JSON Schema, and saves', async () => {
        const editPayload: BlueprintEditPayload = {
            schema: {
                kind: 'blueprint',
                key: 'collections/articles/article',
                handle: 'article',
                namespace: 'collections/articles',
                title: 'Article',
                description: null,
                icon: null,
                color: null,
                sourcePath: 'blueprints/collections/articles/article.yaml',
                etag: 'etag-v1',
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
                                validate: [],
                                config: {},
                            },
                        ],
                    },
                ],
            },
            yamlPreview: 'handle: article\ntitle: Article\n',
            jsonSchema: { type: 'object', properties: { title: { type: 'string' } } },
            usedByCount: 12,
            fieldTypes: [
                { value: 'text', label: 'Text', group: 'Text', description: 'Single-line' },
                {
                    value: 'aesop',
                    label: 'Aesop Rich Text',
                    group: 'Rich Content',
                    description: 'Structured rich text',
                },
                {
                    value: 'replicator',
                    label: 'Replicator',
                    group: 'Structured',
                    description: 'Modular blocks',
                },
            ],
            fieldsets: [
                { handle: 'seo', title: 'SEO Metadata', description: null, fieldCount: 2 },
            ],
            blocks: [{ handle: 'callout', title: 'Callout', description: null, fieldCount: 2 }],
            collections: [{ handle: 'articles', title: 'Articles', description: null, fieldCount: 12 }],
            taxonomies: [],
            disks: ['public'],
            colorPresets: ['#C84E1D'],
            saveUrl: '/cp/blueprints/collections/articles/article',
            previewUrl: '/cp/blueprints/preview',
            indexUrl: '/cp/blueprints',
        };
        mockPageProps = { ...sharedBase, ...editPayload };

        const fetchMock = vi.fn().mockImplementation(async (input: RequestInfo | URL, init?: RequestInit) => {
            const url = String(input);
            if (url.includes('/cp/blueprints/preview')) {
                return new Response(
                    JSON.stringify({
                        valid: true,
                        yaml: 'handle: article\ntitle: Article\n# includes aesop + import: seo\n',
                        jsonSchema: {
                            type: 'object',
                            properties: {
                                title: { type: 'string' },
                                body: { type: 'array' },
                                meta_title: { type: 'string' },
                            },
                        },
                        errors: [],
                    }),
                    { status: 200, headers: { 'Content-Type': 'application/json' } },
                );
            }
            if (init?.method === 'PUT') {
                return new Response(
                    JSON.stringify({
                        ok: true,
                        etag: 'etag-v2',
                        yaml: 'handle: article\ntitle: Article\n',
                        jsonSchema: { type: 'object', properties: { title: { type: 'string' } } },
                        message: 'Saved "Article".',
                    }),
                    { status: 200, headers: { 'Content-Type': 'application/json' } },
                );
            }
            return new Response('{}', { status: 200 });
        });
        globalThis.fetch = fetchMock as unknown as typeof fetch;

        render(
            <TooltipProvider>
                <BlueprintEditPage />
            </TooltipProvider>,
        );

        // Add Aesop Rich Text field from library + import SEO fieldset
        fireEvent.click(document.querySelector('[data-add-fieldtype="aesop"]')!);
        fireEvent.click(document.querySelector('[data-import-fieldset="seo"]')!);

        expect(document.querySelector('[data-builder-tile="body"]')).toBeInTheDocument();
        expect(document.querySelector('[data-builder-tile="import:seo"]')).toBeInTheDocument();

        // Switch to YAML preview tab -> compiles live preview via POST /cp/blueprints/preview
        fireEvent.click(screen.getByRole('tab', { name: /yaml/i }));
        await waitFor(() => {
            expect(screen.getByTestId('blueprint-yaml-preview')).toHaveTextContent(
                'includes aesop + import: seo',
            );
        });

        // Switch to JSON Schema tab
        fireEvent.click(screen.getByRole('tab', { name: /json schema/i }));
        expect(screen.getByTestId('blueprint-json-schema-preview')).toHaveTextContent('meta_title');

        // Save blueprint
        await act(async () => {
            fireEvent.click(screen.getByRole('button', { name: /save blueprint/i }));
        });

        await waitFor(() => {
            expect(
                fetchMock.mock.calls.some(
                    ([url, init]) =>
                        String(url) === '/cp/blueprints/collections/articles/article' &&
                        (init as RequestInit)?.method === 'PUT',
                ),
            ).toBe(true);
        });
    });
});

describe('Globals/Edit & Settings/Index (T4.11)', () => {
    const originalFetch = globalThis.fetch;

    afterEach(() => {
        globalThis.fetch = originalFetch;
    });

    it('renders Globals/Edit reusing BlueprintForm and persists edits via PUT /cp/globals/site', async () => {
        const globalsPayload: GlobalsEditPayload = {
            empty: false,
            global: {
                handle: 'site',
                title: 'Site Settings',
                site: 'default',
                blueprint: 'globals/site',
                sourcePath: 'content/globals/site.yaml',
                etag: 'g-v1',
                data: {
                    site_name: 'Fieldnotes Journal',
                    tagline: 'Slow craft',
                },
                saveUrl: '/cp/globals/site',
                blueprintEditUrl: '/cp/blueprints/globals/site',
            },
            blueprint: {
                key: 'globals/site',
                handle: 'site',
                namespace: 'globals',
                title: 'Site Settings',
                sections: [
                    {
                        key: 'identity',
                        display: 'Brand & Identity',
                        placement: 'main',
                        fields: [
                            {
                                handle: 'site_name',
                                display: 'Site Name',
                                type: 'text',
                                required: true,
                                localizable: true,
                                width: 50,
                                isMultiple: false,
                                validate: [],
                                config: {},
                            },
                            {
                                handle: 'tagline',
                                display: 'Tagline',
                                type: 'text',
                                required: false,
                                localizable: true,
                                width: 50,
                                isMultiple: false,
                                validate: [],
                                config: {},
                            },
                        ],
                    },
                ],
            },
            jsonSchema: {
                type: 'object',
                required: ['site_name'],
                properties: {
                    site_name: { type: 'string', minLength: 1 },
                    tagline: { type: 'string' },
                },
            },
            locales: [],
            globalsNav: [{ handle: 'site', title: 'Site Settings', editUrl: '/cp/globals/site' }],
            hydratedRelations: { entries: {}, terms: {}, assets: {} },
            colorPresets: ['#C84E1D'],
            canEdit: true,
        };
        mockPageProps = { ...sharedBase, ...globalsPayload };

        const fetchMock = vi.fn().mockResolvedValue(
            new Response(JSON.stringify({ ok: true, etag: 'g-v2', message: 'Saved.' }), {
                status: 200,
                headers: { 'Content-Type': 'application/json' },
            }),
        );
        globalThis.fetch = fetchMock as unknown as typeof fetch;

        render(
            <TooltipProvider>
                <GlobalsEditPage />
            </TooltipProvider>,
        );

        const siteNameInput = screen.getByLabelText(/site name/i);
        fireEvent.change(siteNameInput, { target: { value: 'Updated Fieldnotes' } });

        await act(async () => {
            fireEvent.click(screen.getByRole('button', { name: /save changes/i }));
        });

        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledWith(
                '/cp/globals/site',
                expect.objectContaining({ method: 'PUT' }),
            );
        });
    });

    it('preserves active tab and main scroll position when switching locales in Globals/Edit', () => {
        const makeGlobalsPayload = (site: 'default' | 'en'): GlobalsEditPayload => ({
            empty: false,
            global: {
                handle: 'site',
                title: 'Site Settings',
                site,
                blueprint: 'globals/site',
                sourcePath: `content/globals/${site}/site.yaml`,
                etag: `g-${site}`,
                data: { site_name: site === 'default' ? 'Συλλαμπούμ' : 'Syllaboom', seo_title: '' },
                saveUrl: '/cp/globals/site',
                blueprintEditUrl: '/cp/blueprints/globals/site',
            },
            blueprint: {
                key: 'globals/site',
                handle: 'site',
                namespace: 'globals',
                title: 'Site Settings',
                sections: [
                    {
                        key: 'identity',
                        display: 'Identity',
                        placement: 'main',
                        fields: [
                            {
                                handle: 'site_name',
                                display: 'Site Name',
                                type: 'text',
                                required: true,
                                localizable: true,
                                width: 100,
                                isMultiple: false,
                                validate: [],
                                config: {},
                            },
                        ],
                    },
                    {
                        key: 'seo',
                        display: 'SEO',
                        placement: 'main',
                        fields: [
                            {
                                handle: 'seo_title',
                                display: 'SEO Title',
                                type: 'text',
                                required: false,
                                localizable: true,
                                width: 100,
                                isMultiple: false,
                                validate: [],
                                config: {},
                            },
                        ],
                    },
                ],
            },
            jsonSchema: { type: 'object', properties: {} },
            locales: [
                {
                    site: 'default',
                    locale: 'el',
                    code: 'EL',
                    name: 'Συλλαμπούμ',
                    isDefault: true,
                    isCurrent: site === 'default',
                    exists: true,
                    editUrl: '/cp/globals/site?site=default',
                },
                {
                    site: 'en',
                    locale: 'en',
                    code: 'EN',
                    name: 'Syllaboom',
                    isDefault: false,
                    isCurrent: site === 'en',
                    exists: true,
                    editUrl: '/cp/globals/site?site=en',
                },
            ],
            globalsNav: [{ handle: 'site', title: 'Site Settings', editUrl: '/cp/globals/site' }],
            hydratedRelations: { entries: {}, terms: {}, assets: {} },
            colorPresets: ['#C84E1D'],
            canEdit: true,
        });

        mockPageProps = { ...sharedBase, ...makeGlobalsPayload('default') };
        const firstRender = render(
            <TooltipProvider>
                <GlobalsEditPage />
            </TooltipProvider>,
        );

        fireEvent.click(screen.getByRole('tab', { name: /SEO/ }));
        expect(screen.getByRole('tab', { name: /SEO/ })).toHaveAttribute('aria-selected', 'true');

        const mainBefore = document.querySelector<HTMLElement>('main[scroll-region]')!;
        mainBefore.scrollTop = 275;

        const enLink = screen.getByRole('link', { name: 'EN' });
        expect(enLink).toHaveAttribute('data-preserve-scroll', 'true');
        fireEvent.click(enLink);

        firstRender.unmount();
        mockPageProps = { ...sharedBase, ...makeGlobalsPayload('en') };
        render(
            <TooltipProvider>
                <GlobalsEditPage />
            </TooltipProvider>,
        );

        expect(screen.getByRole('tab', { name: /SEO/ })).toHaveAttribute('aria-selected', 'true');
        expect(document.querySelector<HTMLElement>('main[scroll-region]')!.scrollTop).toBe(275);
    });

    it('routes Globals/Edit left-rail site switching to sibling locales and falls back to POST /cp/sites/switch', async () => {
        mockRouter.visit.mockReset();
        mockRouter.post.mockReset();

        const sites = [
            {
                handle: 'default',
                name: 'Συλλαμπούμ',
                locale: 'el',
                urlPrefix: '/',
                domain: 'syllaboom.gr',
                monogram: 'SY',
                isDefault: true,
            },
            {
                handle: 'en',
                name: 'Syllaboom',
                locale: 'en',
                urlPrefix: '/en',
                domain: 'syllaboom.gr',
                monogram: 'EN',
                isDefault: false,
            },
        ];

        // Viewing the `en` global while session activeSite is still `default`.
        const globalsPayload: GlobalsEditPayload = {
            empty: false,
            global: {
                handle: 'site',
                title: 'Site Settings',
                site: 'en',
                blueprint: 'globals/site',
                sourcePath: 'content/globals/en/site.yaml',
                etag: 'g-en',
                data: { site_name: 'Syllaboom' },
                saveUrl: '/cp/globals/site',
                blueprintEditUrl: '/cp/blueprints/globals/site',
            },
            blueprint: {
                key: 'globals/site',
                handle: 'site',
                namespace: 'globals',
                title: 'Site Settings',
                sections: [
                    {
                        key: 'identity',
                        display: 'Identity',
                        placement: 'main',
                        fields: [
                            {
                                handle: 'site_name',
                                display: 'Site Name',
                                type: 'text',
                                required: true,
                                localizable: true,
                                width: 100,
                                isMultiple: false,
                                validate: [],
                                config: {},
                            },
                        ],
                    },
                ],
            },
            jsonSchema: { type: 'object', properties: {} },
            locales: [
                {
                    site: 'default',
                    locale: 'el',
                    code: 'EL',
                    name: 'Συλλαμπούμ',
                    isDefault: true,
                    isCurrent: false,
                    exists: true,
                    editUrl: '/cp/globals/site?site=default',
                },
                {
                    site: 'en',
                    locale: 'en',
                    code: 'EN',
                    name: 'Syllaboom',
                    isDefault: false,
                    isCurrent: true,
                    exists: true,
                    editUrl: '/cp/globals/site?site=en',
                },
            ],
            globalsNav: [{ handle: 'site', title: 'Site Settings', editUrl: '/cp/globals/site' }],
            hydratedRelations: { entries: {}, terms: {}, assets: {} },
            colorPresets: ['#C84E1D'],
            canEdit: true,
        };

        mockPageProps = {
            ...sharedBase,
            sites,
            activeSite: sites[0],
            ...globalsPayload,
        };

        render(
            <TooltipProvider>
                <GlobalsEditPage />
            </TooltipProvider>,
        );

        // Left rail displays the current global's site (`Syllaboom`), not the stale session site.
        const railBtn = screen.getByRole('button', { name: 'Switch site: Syllaboom' });
        fireEvent.keyDown(railBtn, { key: 'Enter' });
        fireEvent.click(await screen.findByRole('menuitem', { name: /Συλλαμπούμ/ }));
        expect(mockRouter.visit).toHaveBeenCalledWith('/cp/globals/site?site=default', {
            preserveScroll: true,
        });

        // Choosing `en` (already current global locale, but differs from session activeSite `default`) syncs session site.
        fireEvent.keyDown(railBtn, { key: 'Enter' });
        fireEvent.click(await screen.findByRole('menuitem', { name: /Syllaboom/ }));
        expect(mockRouter.post).toHaveBeenCalledWith(
            '/cp/sites/switch',
            { site: 'en' },
            { preserveScroll: true, preserveState: false },
        );
    });

    it('renders Settings/Index with WCAG AA contrast check and executes Validate Project & Rebuild FTS5 actions', async () => {
        const settingsPayload: SettingsIndexPayload = {
            brand: {
                name: 'Fieldnotes Studio',
                accentHex: '#1B1B1F',
                cpPrefix: '/cp',
                accentPresets: ['#1B1B1F', '#1D4ED8'],
            },
            sites: [
                {
                    handle: 'default',
                    name: 'Fieldnotes Journal',
                    locale: 'en',
                    urlPrefix: '/',
                    url: 'https://fieldnotes.dev',
                    domain: 'fieldnotes.dev',
                    isDefault: true,
                    fallbackSite: null,
                },
            ],
            media: {
                maxUploadBytes: 5242880,
                maxUploadLabel: '5.0 MB',
                maxWidth: 4096,
                maxHeight: 4096,
                allowedMimeTypes: ['image/png', 'image/jpeg'],
                presets: [
                    {
                        name: 'thumb',
                        width: 320,
                        height: 320,
                        fit: 'cover',
                        quality: 80,
                        format: 'webp',
                    },
                ],
            },
            git: { enabled: false, branch: 'main', autoCommit: false, commitTemplate: '' },
            mcp: {
                enabled: true,
                httpPath: '/mcp',
                draftOnlyPolicy: true,
                rateLimitPerMinute: 120,
                activeTokenCount: 2,
            },
            users: [
                {
                    id: 1,
                    name: 'Theo Brennan',
                    email: 'theo@fieldnotes.dev',
                    initials: 'TB',
                    isSuperAdmin: true,
                    roles: ['Admin'],
                },
            ],
            roles: [
                {
                    id: 1,
                    handle: 'editor',
                    title: 'Editor',
                    permissions: ['entries.view', 'entries.edit'],
                },
            ],
            maintenance: {
                entriesCount: 12,
                termsCount: 4,
                blueprintsCount: 5,
                globalsCount: 2,
                assetsCount: 18,
                configPath: 'config/stoke.yaml',
                validateUrl: '/cp/settings/validate',
                reindexUrl: '/cp/settings/reindex',
            },
            saveUrl: '/cp/settings',
        };
        mockPageProps = { ...sharedBase, ...settingsPayload };

        const fetchMock = vi.fn().mockImplementation(async (input: RequestInfo | URL) => {
            const url = String(input);
            if (url.includes('/cp/settings/validate')) {
                return new Response(
                    JSON.stringify({
                        ok: true,
                        valid: true,
                        errorCount: 0,
                        warningCount: 1,
                        durationMs: 14,
                        checkedAt: '2026-12-18T12:00:00Z',
                        diagnostics: [
                            {
                                severity: 'warning',
                                category: 'schema',
                                file: 'blueprints/collections/articles/article.yaml',
                                fieldPath: 'fields.subtitle',
                                rule: 'unused_blueprint_field',
                                message: 'Unused field subtitle.',
                                fixHint: 'Populate or remove field.',
                            },
                        ],
                    }),
                    { status: 200, headers: { 'Content-Type': 'application/json' } },
                );
            }
            if (url.includes('/cp/settings/reindex')) {
                return new Response(
                    JSON.stringify({
                        ok: true,
                        indexedDocuments: 16,
                        durationMs: 9,
                        rebuiltAt: '2026-12-18T12:00:00Z',
                        message: 'Rebuilt FTS5 index (16 documents in 9 ms).',
                    }),
                    { status: 200, headers: { 'Content-Type': 'application/json' } },
                );
            }
            return new Response(JSON.stringify({ ok: true }), { status: 200 });
        });
        globalThis.fetch = fetchMock as unknown as typeof fetch;

        render(
            <TooltipProvider>
                <SettingsIndexPage />
            </TooltipProvider>,
        );

        // Live WCAG AA badge renders for Ink #1B1B1F
        expect(screen.getByTestId('accent-contrast-badge')).toHaveTextContent('WCAG AA pass');

        // Trigger on-demand ProjectValidator
        await act(async () => {
            fireEvent.click(screen.getByTestId('btn-validate-project'));
        });
        await waitFor(() => {
            expect(screen.getByTestId('validation-diagnostics')).toHaveTextContent(
                'Unused field subtitle.',
            );
        });

        // Trigger on-demand FTS5 Reindex
        await act(async () => {
            fireEvent.click(screen.getByTestId('btn-rebuild-fts5'));
        });
        await waitFor(() => {
            expect(screen.getByTestId('reindex-result')).toHaveTextContent('16 indexed');
        });
    });

    it('sends only changed fields from Settings/Index so untouched placeholders and sites are never overwritten', async () => {
        const settingsPayload: SettingsIndexPayload = {
            brand: {
                name: 'Fieldnotes Studio',
                accentHex: '#1B1B1F',
                cpPrefix: '/cp',
                accentPresets: ['#1B1B1F', '#1D4ED8'],
            },
            sites: [
                {
                    handle: 'default',
                    name: 'Fieldnotes Journal',
                    locale: 'en',
                    urlPrefix: '/',
                    url: 'http://127.0.0.1:8462',
                    domain: '127.0.0.1:8462',
                    isDefault: true,
                    fallbackSite: null,
                },
            ],
            media: {
                maxUploadBytes: 5242880,
                maxUploadLabel: '5.0 MB',
                maxWidth: 4096,
                maxHeight: 4096,
                allowedMimeTypes: ['image/png', 'image/jpeg'],
                presets: [],
            },
            git: { enabled: false, branch: 'main', autoCommit: false, commitTemplate: '' },
            mcp: {
                enabled: true,
                httpPath: '/mcp',
                draftOnlyPolicy: true,
                rateLimitPerMinute: 120,
                activeTokenCount: 0,
            },
            users: [],
            roles: [],
            maintenance: {
                entriesCount: 1,
                termsCount: 0,
                blueprintsCount: 1,
                globalsCount: 1,
                assetsCount: 0,
                configPath: 'config/stoke.yaml',
                validateUrl: '/cp/settings/validate',
                reindexUrl: '/cp/settings/reindex',
            },
            saveUrl: '/cp/settings',
        };
        mockPageProps = { ...sharedBase, ...settingsPayload };

        const fetchMock = vi.fn().mockResolvedValue(
            new Response(JSON.stringify({ ok: true, message: 'Settings saved and reloaded.' }), {
                status: 200,
                headers: { 'Content-Type': 'application/json' },
            }),
        );
        globalThis.fetch = fetchMock as unknown as typeof fetch;

        const { unmount } = render(
            <TooltipProvider>
                <SettingsIndexPage />
            </TooltipProvider>,
        );

        // 1. Change ONLY brand name -> payload must contain ONLY brandName (no accentHex, no sites)
        fireEvent.change(screen.getByLabelText(/brand name/i), {
            target: { value: 'Renamed Studio' },
        });
        await act(async () => {
            fireEvent.click(screen.getByRole('button', { name: /save changes/i }));
        });
        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledTimes(1);
        });
        const firstBody = JSON.parse(String((fetchMock.mock.calls[0][1] as RequestInit).body));
        expect(firstBody).toEqual({ brandName: 'Renamed Studio' });

        unmount();
        fetchMock.mockClear();

        // 2. Change ONLY accent color -> payload must contain ONLY accentHex (no brandName, no sites)
        const { unmount: unmount2 } = render(
            <TooltipProvider>
                <SettingsIndexPage />
            </TooltipProvider>,
        );
        fireEvent.change(screen.getByLabelText(/accent color/i), {
            target: { value: '#1D4ED8' },
        });
        await act(async () => {
            fireEvent.click(screen.getByRole('button', { name: /save changes/i }));
        });
        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledTimes(1);
        });
        const secondBody = JSON.parse(String((fetchMock.mock.calls[0][1] as RequestInit).body));
        expect(secondBody).toEqual({ accentHex: '#1D4ED8' });

        unmount2();
        fetchMock.mockClear();

        // 3. Edit ONLY a site name -> payload must contain ONLY sites (no brandName/accentHex) and
        //    must omit the untouched resolved site URL while sending originalHandle.
        render(
            <TooltipProvider>
                <SettingsIndexPage />
            </TooltipProvider>,
        );
        fireEvent.click(screen.getByRole('button', { name: /manage sites/i }));
        const siteNameInput = screen.getByDisplayValue('Fieldnotes Journal');
        fireEvent.change(siteNameInput, { target: { value: 'Fieldnotes UK' } });
        await act(async () => {
            fireEvent.click(screen.getByRole('button', { name: /save changes/i }));
        });
        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledTimes(1);
        });
        const thirdBody = JSON.parse(String((fetchMock.mock.calls[0][1] as RequestInit).body));
        expect(thirdBody.brandName).toBeUndefined();
        expect(thirdBody.accentHex).toBeUndefined();
        expect(thirdBody.sites).toEqual([
            {
                handle: 'default',
                originalHandle: 'default',
                name: 'Fieldnotes UK',
                locale: 'en',
                urlPrefix: '/',
                isDefault: true,
                fallbackSite: null,
            },
        ]);
    });
});
