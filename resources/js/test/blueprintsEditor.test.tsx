import * as React from 'react';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { toast } from 'sonner';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { TooltipProvider } from '@/components/ui/tooltip';
import { resetSaveScopeRegistryForTest } from '@/hooks/useHotkeys';
import BlueprintEditPage from '@/pages/Blueprints/Edit';
import BlueprintsIndexPage from '@/pages/Blueprints/Index';
import type { SharedPageProps } from '@/types/inertia';
import type {
    BlueprintEditPayload,
    BlueprintsIndexPayload,
    EditableInlineFieldEntry,
    EditableSchemaDocDto,
    EditableSectionDto,
} from '@/types/schemaBuilder';

type RouterListener = (event: unknown) => void;

const routerMock = vi.hoisted(() => {
    const listeners = new Map<string, Set<(event: unknown) => void>>();
    return {
        listeners,
        get: vi.fn(),
        visit: vi.fn(),
        reload: vi.fn(),
        post: vi.fn(),
        on: vi.fn((name: string, cb: (event: unknown) => void) => {
            const set = listeners.get(name) ?? new Set();
            set.add(cb);
            listeners.set(name, set);
            return () => {
                set.delete(cb);
            };
        }),
    };
});

let mockPageProps: Record<string, unknown> = {};

vi.mock('sonner', () => ({
    toast: Object.assign(vi.fn(), {
        success: vi.fn(),
        error: vi.fn(),
        warning: vi.fn(),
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
    router: routerMock,
    usePage: () => ({ props: mockPageProps }),
}));

const sharedBase: SharedPageProps = {
    brand: { name: 'Fieldnotes Studio', accentHex: '#1B1B1F', cpPrefix: '/cp' },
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
            { handle: 'articles', title: 'Articles', entryCount: 12, routePattern: '/articles/{slug}' },
        ],
        taxonomies: [],
        globals: [],
        navigationsCount: 0,
        assetsCount: 0,
        git: { enabled: false, branch: 'main', ahead: 0, syncedLabel: 'local files' },
    },
    sites: [],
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

function jsonResponse(body: unknown, status = 200): Response {
    return new Response(JSON.stringify(body), {
        status,
        headers: { 'Content-Type': 'application/json' },
    });
}

function textField(handle: string, display: string, extra: Partial<EditableInlineFieldEntry> = {}) {
    return {
        handle,
        display,
        type: 'text',
        required: false,
        localizable: true,
        width: 100,
        validate: [],
        config: {},
        ...extra,
    } as EditableInlineFieldEntry;
}

// ============================================================================
// Blueprints/Edit
// ============================================================================

const SAVE_URL = '/cp/blueprints/collections/articles/article';
const PREVIEW_URL = '/cp/blueprints/preview';

function makeSchema(overrides: Partial<EditableSchemaDocDto> = {}): EditableSchemaDocDto {
    const sections: EditableSectionDto[] = [
        {
            key: 'main',
            display: 'Content',
            placement: 'main',
            fields: [
                textField('title', 'Title', { required: true }),
                textField('summary', 'Summary', { type: 'textarea' }),
            ],
        },
        {
            key: 'meta',
            display: 'Meta',
            placement: 'sidebar',
            fields: [{ import: 'seo' }],
        },
    ];
    return {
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
        sections,
        ...overrides,
    };
}

function makeEditPayload(schema: EditableSchemaDocDto = makeSchema()): BlueprintEditPayload {
    return {
        schema,
        yamlPreview: 'handle: article\ntitle: Article\n',
        jsonSchema: { type: 'object', properties: { title: { type: 'string' } } },
        usedByCount: 12,
        fieldTypes: [
            { value: 'text', label: 'Text', group: 'Text', description: 'Single-line' },
            { value: 'textarea', label: 'Textarea', group: 'Text', description: 'Multi-line' },
            { value: 'slug', label: 'Slug', group: 'Text', description: 'URL slug' },
            { value: 'aesop', label: 'Aesop Rich Text', group: 'Rich Content', description: 'Rich' },
            { value: 'code', label: 'Code', group: 'Rich Content', description: 'Code' },
            { value: 'replicator', label: 'Replicator', group: 'Structured', description: 'Blocks' },
            { value: 'group', label: 'Group', group: 'Structured', description: 'Nested' },
            { value: 'select', label: 'Select', group: 'Choice', description: 'Dropdown' },
            { value: 'checkboxes', label: 'Checkboxes', group: 'Choice', description: 'Multi' },
            { value: 'toggle', label: 'Toggle', group: 'Choice', description: 'Boolean' },
            { value: 'entries', label: 'Entries', group: 'Relations', description: 'Entries' },
            { value: 'terms', label: 'Terms', group: 'Relations', description: 'Terms' },
            { value: 'asset', label: 'Asset', group: 'Media', description: 'Files' },
        ],
        fieldsets: [
            { handle: 'seo', title: 'SEO Metadata', description: null, fieldCount: 3 },
            {
                handle: 'social',
                title: 'Social Cards',
                description: null,
                icon: 'share-2',
                fieldCount: 1,
            },
        ],
        blocks: [
            { handle: 'callout', title: 'Callout', description: null, fieldCount: 2 },
            { handle: 'quote', title: 'Pull Quote', description: null, fieldCount: 1 },
        ],
        collections: [
            { handle: 'articles', title: 'Articles', description: null, fieldCount: 12 },
            { handle: 'notes', title: 'Field Notes', description: null, fieldCount: 4 },
        ],
        taxonomies: [{ handle: 'topics', title: 'Topics', description: null, fieldCount: 2 }],
        disks: ['public'],
        colorPresets: ['#C84E1D'],
        saveUrl: SAVE_URL,
        previewUrl: PREVIEW_URL,
        indexUrl: '/cp/blueprints',
    };
}

type SaveResponder = (body: Record<string, unknown>) => Response | Promise<Response>;

function installFetch(opts: {
    onSave?: SaveResponder;
    onPreview?: (body: Record<string, unknown>) => Response | Promise<Response>;
} = {}) {
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const body = init?.body ? (JSON.parse(String(init.body)) as Record<string, unknown>) : {};
        if (url === PREVIEW_URL) {
            if (opts.onPreview) return opts.onPreview(body);
            return jsonResponse({ valid: true, yaml: 'handle: article\n# live\n', jsonSchema: {}, errors: [] });
        }
        if (url === SAVE_URL && init?.method === 'PUT') {
            if (opts.onSave) return opts.onSave(body);
            return jsonResponse({
                ok: true,
                etag: 'etag-v2',
                yaml: 'handle: article\n# saved\n',
                jsonSchema: { type: 'object' },
                message: 'Saved "Article".',
            });
        }
        return jsonResponse({});
    });
    globalThis.fetch = fetchMock as unknown as typeof fetch;
    return fetchMock;
}

function saveBodies(fetchMock: ReturnType<typeof installFetch>): Array<Record<string, unknown>> {
    return fetchMock.mock.calls
        .filter(([url, init]) => String(url) === SAVE_URL && (init as RequestInit)?.method === 'PUT')
        .map(([, init]) => JSON.parse(String((init as RequestInit).body)) as Record<string, unknown>);
}

function renderEdit(schema: EditableSchemaDocDto = makeSchema(), payload?: BlueprintEditPayload) {
    mockPageProps = { ...sharedBase, ...(payload ?? makeEditPayload(schema)) };
    return render(
        <TooltipProvider>
            <BlueprintEditPage />
        </TooltipProvider>,
    );
}

function tile(handle: string): HTMLElement {
    const el = document.querySelector<HTMLElement>(`[data-builder-tile="${handle}"]`);
    if (!el) throw new Error(`No builder tile for ${handle}`);
    return el;
}

function section(key: string): HTMLElement {
    const el = document.querySelector<HTMLElement>(`[data-builder-section="${key}"]`);
    if (!el) throw new Error(`No builder section ${key}`);
    return el;
}

function sectionKeys(): string[] {
    return Array.from(document.querySelectorAll('[data-builder-section]')).map(
        (el) => el.getAttribute('data-builder-section') ?? '',
    );
}

function tilesIn(sectionKey: string): string[] {
    return Array.from(section(sectionKey).querySelectorAll('[data-builder-tile]')).map(
        (el) => el.getAttribute('data-builder-tile') ?? '',
    );
}

function saveButton(): HTMLElement {
    return screen.getByRole('button', { name: /save blueprint/i });
}

async function clickSave() {
    await act(async () => {
        fireEvent.click(saveButton());
    });
}

type SavedSection = { key: string; display: string; placement: string; fields: Array<Record<string, unknown>> };

function lastSavedSections(fetchMock: ReturnType<typeof installFetch>): SavedSection[] {
    const bodies = saveBodies(fetchMock);
    return bodies[bodies.length - 1].sections as SavedSection[];
}

describe('Blueprints/Edit visual builder', () => {
    const originalFetch = globalThis.fetch;

    beforeEach(() => {
        vi.mocked(toast).mockClear();
        vi.mocked(toast.success).mockClear();
        vi.mocked(toast.error).mockClear();
        routerMock.visit.mockClear();
        routerMock.listeners.clear();
    });

    afterEach(() => {
        globalThis.fetch = originalFetch;
        resetSaveScopeRegistryForTest();
    });

    it('starts clean with the first field selected and save disabled', () => {
        installFetch();
        renderEdit();

        expect(screen.getByText('Field Config')).toBeInTheDocument();
        expect(screen.getByLabelText('Display label')).toHaveValue('Title');
        expect(screen.getByLabelText('Handle')).toHaveValue('title');
        expect(saveButton()).toBeDisabled();
        expect(screen.queryByText('Unsaved changes')).not.toBeInTheDocument();
        // Required marker and fieldset field count on the import tile
        expect(within(tile('title')).getByTitle('Required')).toBeInTheDocument();
        expect(within(tile('import:seo')).getByText('3 fields')).toBeInTheDocument();
        expect(screen.getByText('Used by 12')).toBeInTheDocument();
    });

    it('shows fieldtype and fieldset icons in the library, tiles and type picker', async () => {
        installFetch();
        renderEdit();

        for (const button of document.querySelectorAll('[data-add-fieldtype]')) {
            const type = button.getAttribute('data-add-fieldtype');
            expect(button.querySelector(`[data-fieldtype-icon="${type}"]`)).not.toBeNull();
        }
        expect(
            document.querySelector('[data-import-fieldset="seo"] [data-fieldset-icon="seo"]'),
        ).not.toBeNull();
        expect(tile('import:seo').querySelector('[data-fieldset-icon="seo"]')).not.toBeNull();
        expect(tile('title').querySelector('[data-fieldtype-icon="text"]')).not.toBeNull();

        // A fieldset's own `icon:` reaches the library row and its import tile
        const social = document.querySelector<HTMLElement>('[data-import-fieldset="social"]')!;
        expect(social.querySelector('.lucide-share-2')).not.toBeNull();
        fireEvent.click(social);
        expect(tile('import:social').querySelector('.lucide-share-2')).not.toBeNull();
        fireEvent.click(tile('title'));

        const picker = screen.getByLabelText('Field type');
        await act(async () => {
            fireEvent.change(picker, { target: { value: 'select' } });
        });
        expect(picker.parentElement?.querySelector('[data-fieldtype-icon="select"]')).not.toBeNull();
        expect(tile('title').querySelector('[data-fieldtype-icon="select"]')).not.toBeNull();
    });

    it('shows the empty inspector when the schema has no fields', () => {
        installFetch();
        renderEdit(
            makeSchema({ sections: [{ key: 'main', display: 'Content', placement: 'main', fields: [] }] }),
        );

        expect(screen.getByText('Inspector')).toBeInTheDocument();
        expect(screen.getByText(/select a field tile or fieldset import/i)).toBeInTheDocument();
        expect(screen.getByText(/click any field type in the left library/i)).toBeInTheDocument();
        // Only one section: no delete control
        expect(screen.queryByRole('button', { name: /delete section/i })).not.toBeInTheDocument();
    });

    it('edits schema title, description and field display/handle, then discards back to baseline', () => {
        installFetch();
        renderEdit();

        fireEvent.change(screen.getByLabelText('Schema title'), { target: { value: 'Long Read' } });
        fireEvent.change(screen.getByLabelText(/description \(for editors/i), {
            target: { value: 'Essays' },
        });
        fireEvent.change(screen.getByLabelText('Display label'), { target: { value: 'Headline' } });
        fireEvent.change(screen.getByLabelText('Handle'), { target: { value: 'HeadLine' } });

        // Handle input lowercases as you type; tile re-keys on the new handle
        expect(screen.getByLabelText('Handle')).toHaveValue('headline');
        expect(within(tile('headline')).getByText('Headline')).toBeInTheDocument();
        expect(screen.getByText('Unsaved changes')).toBeInTheDocument();
        expect(saveButton()).toBeEnabled();

        fireEvent.click(screen.getByRole('button', { name: 'Discard' }));

        expect(toast).toHaveBeenCalledWith('Discarded unsaved schema changes.');
        expect(screen.getByLabelText('Schema title')).toHaveValue('Article');
        expect(screen.getByLabelText(/description \(for editors/i)).toHaveValue('');
        expect(tile('title')).toBeInTheDocument();
        expect(screen.queryByText('Unsaved changes')).not.toBeInTheDocument();
    });

    it('adds fields from the library with unique handles and type-specific default config', async () => {
        const fetchMock = installFetch();
        renderEdit();

        // Add into the active (first) section
        for (const type of ['text', 'text', 'slug', 'code', 'select', 'replicator', 'aesop', 'group', 'toggle']) {
            fireEvent.click(document.querySelector(`[data-add-fieldtype="${type}"]`)!);
        }

        expect(tilesIn('main')).toEqual([
            'title',
            'summary',
            'text',
            'text_2',
            'slug',
            'code_snippet',
            'select',
            'blocks',
            'body',
            'group',
            'enabled',
        ]);
        // Newly added field is selected in the inspector
        expect(screen.getByLabelText('Handle')).toHaveValue('enabled');

        await clickSave();
        await waitFor(() => expect(saveBodies(fetchMock)).toHaveLength(1));

        const fields = lastSavedSections(fetchMock)[0].fields;
        const byHandle = Object.fromEntries(fields.map((f) => [f.handle as string, f]));
        expect(byHandle.slug.config).toEqual({ from: 'title' });
        expect(byHandle.code_snippet.config).toEqual({ language: 'rust' });
        expect(byHandle.select.config).toEqual({
            options: { option_a: 'Option A', option_b: 'Option B' },
        });
        expect(byHandle.blocks.config).toEqual({ blocks: [] });
        expect(byHandle.body.config).toEqual({ sets: [] });
        expect(byHandle.group.config).toEqual({ fields: [] });
        expect(byHandle.text.localizable).toBe(true);
        expect(byHandle.enabled.localizable).toBe(false);
    });

    it('filters the field library by label, value or group', () => {
        installFetch();
        renderEdit();

        const filter = screen.getByLabelText('Filter field types');
        fireEvent.change(filter, { target: { value: 'relations' } });
        expect(document.querySelector('[data-add-fieldtype="entries"]')).toBeInTheDocument();
        expect(document.querySelector('[data-add-fieldtype="terms"]')).toBeInTheDocument();
        expect(document.querySelector('[data-add-fieldtype="text"]')).not.toBeInTheDocument();

        fireEvent.change(filter, { target: { value: 'checkbox' } });
        expect(document.querySelectorAll('[data-add-fieldtype]')).toHaveLength(1);

        fireEvent.change(filter, { target: { value: 'zzz-nothing' } });
        expect(document.querySelectorAll('[data-add-fieldtype]')).toHaveLength(0);
    });

    it('removes fields from the tile, keeps the selection pointing at the same field, and clears it when the selected field goes', () => {
        installFetch();
        renderEdit();

        fireEvent.click(tile('summary'));
        expect(screen.getByLabelText('Handle')).toHaveValue('summary');

        // Removing an earlier field shifts the selection index down
        fireEvent.click(screen.getByRole('button', { name: 'Remove field Title' }));
        expect(tilesIn('main')).toEqual(['summary']);
        expect(screen.getByLabelText('Handle')).toHaveValue('summary');

        // Removing via the inspector clears selection
        fireEvent.click(screen.getByRole('button', { name: 'Remove' }));
        expect(document.querySelector('[data-builder-tile="summary"]')).not.toBeInTheDocument();
        expect(screen.getByText('Inspector')).toBeInTheDocument();
        expect(screen.getByText(/click any field type in the left library/i)).toBeInTheDocument();
    });

    it('selects tiles with the keyboard', () => {
        installFetch();
        renderEdit();

        fireEvent.keyDown(tile('summary'), { key: 'Enter' });
        expect(screen.getByLabelText('Handle')).toHaveValue('summary');

        fireEvent.keyDown(tile('import:seo'), { key: ' ' });
        expect(screen.getByText('Fieldset Import')).toBeInTheDocument();

        // Other keys are ignored
        fireEvent.keyDown(tile('title'), { key: 'a' });
        expect(screen.getByText('Fieldset Import')).toBeInTheDocument();
    });

    it('reorders fields within a section with the keyboard drag handle', async () => {
        const fetchMock = installFetch();
        renderEdit();

        // jsdom has no layout: give each tile wrapper a stacked rect so dnd-kit can find neighbours.
        const originalRect = Element.prototype.getBoundingClientRect;
        Element.prototype.getBoundingClientRect = function (this: Element) {
            const tileEl =
                this.querySelector(':scope > [data-builder-tile]') ?? this.closest('[data-builder-tile]');
            const all = Array.from(document.querySelectorAll('[data-builder-tile]'));
            const idx = tileEl ? all.indexOf(tileEl) : -1;
            return idx >= 0 ? new DOMRect(0, idx * 100, 200, 80) : originalRect.call(this);
        };
        const pause = () => act(async () => new Promise((r) => setTimeout(r, 20)));

        try {
            const handle = screen.getByRole('button', { name: 'Reorder field Title' });
            handle.focus();
            fireEvent.keyDown(handle, { code: 'Space', key: ' ' });
            await pause();
            fireEvent.keyDown(document.activeElement ?? handle, { code: 'ArrowDown', key: 'ArrowDown' });
            await pause();
            fireEvent.keyDown(document.activeElement ?? handle, { code: 'Space', key: ' ' });
            await pause();
        } finally {
            Element.prototype.getBoundingClientRect = originalRect;
        }

        expect(tilesIn('main')).toEqual(['summary', 'title']);
        // The moved field stays selected at its new index
        expect(screen.getByLabelText('Handle')).toHaveValue('title');

        await clickSave();
        await waitFor(() => expect(saveBodies(fetchMock)).toHaveLength(1));
        expect(lastSavedSections(fetchMock)[0].fields.map((f) => f.handle)).toEqual(['summary', 'title']);
    });

    it('adds, renames, re-places, reorders and deletes sections', async () => {
        const fetchMock = installFetch();
        renderEdit();

        expect(screen.getAllByRole('button', { name: 'Move section up' })[0]).toBeDisabled();
        expect(screen.getAllByRole('button', { name: 'Move section down' })[1]).toBeDisabled();

        fireEvent.click(screen.getByRole('button', { name: /add section/i }));
        expect(sectionKeys()).toEqual(['main', 'meta', 'section']);
        expect(screen.getByLabelText('Section 3 display name')).toHaveValue('Section 3');

        // The new section is active, so its empty-state button adds into it
        fireEvent.click(within(section('section')).getByRole('button', { name: /add text field/i }));
        expect(tilesIn('section')).toEqual(['text']);

        fireEvent.change(screen.getByLabelText('Section 3 display name'), {
            target: { value: 'Gallery' },
        });
        fireEvent.change(screen.getByLabelText('Section 3 key'), { target: { value: 'Gallery' } });
        expect(sectionKeys()).toEqual(['main', 'meta', 'gallery']);

        fireEvent.click(within(section('gallery')).getByRole('button', { name: 'sidebar' }));

        // Move "gallery" up above "meta"
        fireEvent.click(within(section('gallery')).getByRole('button', { name: 'Move section up' }));
        expect(sectionKeys()).toEqual(['main', 'gallery', 'meta']);

        // Move "main" down below "gallery"
        fireEvent.click(within(section('main')).getByRole('button', { name: 'Move section down' }));
        expect(sectionKeys()).toEqual(['gallery', 'main', 'meta']);

        // Delete "meta"
        fireEvent.click(screen.getByRole('button', { name: 'Delete section Meta' }));
        expect(sectionKeys()).toEqual(['gallery', 'main']);
        expect(screen.getByText('Inspector')).toBeInTheDocument();

        await clickSave();
        await waitFor(() => expect(saveBodies(fetchMock)).toHaveLength(1));
        const saved = lastSavedSections(fetchMock);
        expect(saved.map((s) => [s.key, s.display, s.placement])).toEqual([
            ['gallery', 'Gallery', 'sidebar'],
            ['main', 'Content', 'main'],
        ]);
        expect(saved[0].fields.map((f) => f.handle)).toEqual(['text']);
    });

    it('adds a text field to a non-active empty section when clicking its empty-state button', () => {
        installFetch();
        renderEdit(
            makeSchema({
                sections: [
                    {
                        key: 'main',
                        display: 'Content',
                        placement: 'main',
                        fields: [textField('title', 'Title')],
                    },
                    {
                        key: 'meta',
                        display: 'Meta',
                        placement: 'sidebar',
                        fields: [],
                    },
                ],
            }),
        );

        // Section 0 ("main") is initially active; clicking "Add text field" inside empty section 1
        // ("meta") must add the new field into "meta", NOT into "main".
        fireEvent.click(within(section('meta')).getByRole('button', { name: /add text field/i }));

        expect(tilesIn('main')).toEqual(['title']);
        expect(tilesIn('meta')).toEqual(['text']);
        expect(screen.getByLabelText('Handle')).toHaveValue('text');
    });

    it('keeps the inspector on the same field when its section is moved', () => {
        installFetch();
        renderEdit();

        fireEvent.click(tile('import:seo'));
        expect(screen.getByText('Fieldset Import')).toBeInTheDocument();

        // Move the meta section (holding the selection) up; then move main (the swap partner) down.
        fireEvent.click(within(section('meta')).getByRole('button', { name: 'Move section up' }));
        expect(sectionKeys()).toEqual(['meta', 'main']);
        expect(screen.getByLabelText('Imported Fieldset')).toHaveValue('seo');

        fireEvent.click(tile('summary'));
        fireEvent.click(within(section('main')).getByRole('button', { name: 'Move section up' }));
        expect(sectionKeys()).toEqual(['main', 'meta']);
        expect(screen.getByLabelText('Handle')).toHaveValue('summary');
    });

    it('configures a fieldset import: switch fieldset, set and clear prefix, remove it', async () => {
        const fetchMock = installFetch();
        renderEdit();

        fireEvent.click(tile('import:seo'));
        fireEvent.change(screen.getByLabelText('Handle prefix (optional)'), {
            target: { value: 'og_' },
        });
        expect(within(tile('import:seo')).getByText('prefix: og_')).toBeInTheDocument();

        fireEvent.change(screen.getByLabelText('Imported Fieldset'), { target: { value: 'social' } });
        expect(within(tile('import:social')).getByText('1 field')).toBeInTheDocument();

        await clickSave();
        await waitFor(() => expect(saveBodies(fetchMock)).toHaveLength(1));
        expect(lastSavedSections(fetchMock)[1].fields).toEqual([{ import: 'social', prefix: 'og_' }]);

        // Whitespace-only prefix clears it
        fireEvent.change(screen.getByLabelText('Handle prefix (optional)'), {
            target: { value: '  ' },
        });
        expect(within(tile('import:social')).queryByText(/prefix:/)).not.toBeInTheDocument();

        fireEvent.click(screen.getByRole('button', { name: 'Remove import social' }));
        expect(tilesIn('meta')).toEqual([]);
    });

    it('imports a fieldset into the active section', () => {
        installFetch();
        renderEdit();

        fireEvent.click(section('meta'));
        fireEvent.click(document.querySelector('[data-import-fieldset="social"]')!);
        expect(tilesIn('meta')).toEqual(['import:seo', 'import:social']);
        expect(screen.getByLabelText('Imported Fieldset')).toHaveValue('social');
    });

    it('edits width, required, localizable and instructions, and reflects them on the tile', async () => {
        const fetchMock = installFetch();
        renderEdit();

        fireEvent.click(tile('summary'));
        fireEvent.click(screen.getByRole('button', { name: '50' }));
        expect(screen.getByRole('button', { name: '50' })).toHaveAttribute('aria-pressed', 'true');
        expect(within(tile('summary')).getByText('50%')).toBeInTheDocument();

        expect(within(tile('summary')).queryByTitle('Required')).not.toBeInTheDocument();
        fireEvent.click(screen.getByLabelText('Required'));
        expect(within(tile('summary')).getByTitle('Required')).toBeInTheDocument();

        expect(within(tile('summary')).getByText('Localizable')).toBeInTheDocument();
        fireEvent.click(screen.getByLabelText('Localizable per site'));
        expect(within(tile('summary')).queryByText('Localizable')).not.toBeInTheDocument();

        fireEvent.change(screen.getByLabelText('Instructions'), {
            target: { value: 'One paragraph.' },
        });

        await clickSave();
        await waitFor(() => expect(saveBodies(fetchMock)).toHaveLength(1));
        const summary = lastSavedSections(fetchMock)[0].fields[1];
        expect(summary).toMatchObject({
            handle: 'summary',
            width: 50,
            required: true,
            localizable: false,
            instructions: 'One paragraph.',
        });

        fireEvent.change(screen.getByLabelText('Instructions'), { target: { value: '' } });
        await clickSave();
        await waitFor(() => expect(saveBodies(fetchMock)).toHaveLength(2));
        expect(lastSavedSections(fetchMock)[0].fields[1].instructions).toBeNull();
    });

    it('switches field type and edits select options', async () => {
        const fetchMock = installFetch();
        renderEdit();

        fireEvent.click(tile('summary'));
        fireEvent.change(screen.getByLabelText('Field type'), { target: { value: 'select' } });
        expect(within(tile('summary')).getByText('select')).toBeInTheDocument();

        // No options yet: add two, then rename key and label
        fireEvent.click(screen.getByRole('button', { name: '+ Add option' }));
        fireEvent.click(screen.getByRole('button', { name: '+ Add option' }));
        expect(screen.getByLabelText('Option 2 key')).toHaveValue('option_2');

        fireEvent.change(screen.getByLabelText('Option 1 key'), { target: { value: 'short' } });
        fireEvent.change(screen.getByLabelText('Option 2 label'), { target: { value: 'Long form' } });

        await clickSave();
        await waitFor(() => expect(saveBodies(fetchMock)).toHaveLength(1));
        expect(lastSavedSections(fetchMock)[0].fields[1]).toMatchObject({
            type: 'select',
            config: { options: { short: 'Option 1', option_2: 'Long form' } },
        });
    });

    it('prevents silently merging options when renaming an option key to an existing key', async () => {
        const fetchMock = installFetch();
        renderEdit();

        fireEvent.click(tile('summary'));
        fireEvent.change(screen.getByLabelText('Field type'), { target: { value: 'select' } });
        fireEvent.click(screen.getByRole('button', { name: '+ Add option' }));
        fireEvent.click(screen.getByRole('button', { name: '+ Add option' }));

        // Rename Option 1 key to match Option 2's key ("option_2"): neither row disappears,
        // a duplicate-key warning appears, and saved options are NOT silently collapsed into one.
        fireEvent.change(screen.getByLabelText('Option 1 key'), { target: { value: 'option_2' } });
        expect(screen.getByLabelText('Option 1 key')).toHaveValue('option_2');
        expect(screen.getByLabelText('Option 2 key')).toHaveValue('option_2');
        expect(screen.getByLabelText('Option 1 key')).toHaveAttribute('aria-invalid', 'true');
        expect(screen.getByRole('alert')).toHaveTextContent(/option keys must be unique/i);

        // Finishing the rename to a unique key clears the warning and commits both options.
        fireEvent.change(screen.getByLabelText('Option 1 key'), {
            target: { value: 'option_2_alt' },
        });
        expect(screen.queryByText(/option keys must be unique/i)).not.toBeInTheDocument();

        // Adding another option when `option_2` already exists skips the collision.
        fireEvent.click(screen.getByRole('button', { name: '+ Add option' }));
        expect(screen.getByLabelText('Option 3 key')).toHaveValue('option_3');

        await clickSave();
        await waitFor(() => expect(saveBodies(fetchMock)).toHaveLength(1));
        expect(lastSavedSections(fetchMock)[0].fields[1].config).toEqual({
            options: {
                option_2_alt: 'Option 1',
                option_2: 'Option 2',
                option_3: 'Option 3',
            },
        });
    });

    it('configures replicator blocks and aesop sets', async () => {
        const fetchMock = installFetch();
        renderEdit();

        fireEvent.click(tile('summary'));
        fireEvent.change(screen.getByLabelText('Field type'), { target: { value: 'replicator' } });
        expect(screen.getByText('Allowed Blocks')).toBeInTheDocument();

        fireEvent.click(screen.getByRole('checkbox', { name: /callout/i }));
        fireEvent.click(screen.getByRole('checkbox', { name: /pull quote/i }));
        expect(screen.getByRole('checkbox', { name: /callout/i })).toBeChecked();
        fireEvent.click(screen.getByRole('checkbox', { name: /callout/i }));
        expect(screen.getByRole('checkbox', { name: /callout/i })).not.toBeChecked();

        await clickSave();
        await waitFor(() => expect(saveBodies(fetchMock)).toHaveLength(1));
        expect(lastSavedSections(fetchMock)[0].fields[1].config).toEqual({ blocks: ['quote'] });

        // Unticking the last block removes the key entirely
        fireEvent.click(screen.getByRole('checkbox', { name: /pull quote/i }));
        fireEvent.change(screen.getByLabelText('Field type'), { target: { value: 'aesop' } });
        expect(screen.getByText('Inline Aesop Sets')).toBeInTheDocument();
        fireEvent.click(screen.getByRole('checkbox', { name: /callout/i }));

        await clickSave();
        await waitFor(() => expect(saveBodies(fetchMock)).toHaveLength(2));
        expect(lastSavedSections(fetchMock)[0].fields[1].config).toEqual({ sets: ['callout'] });
    });

    it('explains when no global blocks exist for a replicator', () => {
        installFetch();
        const payload = makeEditPayload();
        payload.blocks = [];
        renderEdit(undefined, payload);

        fireEvent.click(tile('summary'));
        fireEvent.change(screen.getByLabelText('Field type'), { target: { value: 'replicator' } });
        expect(screen.getByText(/no global blocks defined under/i)).toBeInTheDocument();
    });

    it('configures entries collections, terms taxonomies and asset folder/max files without leaking old type config', async () => {
        const fetchMock = installFetch();
        renderEdit();

        fireEvent.click(tile('summary'));
        fireEvent.change(screen.getByLabelText('Field type'), { target: { value: 'entries' } });
        fireEvent.click(screen.getByRole('checkbox', { name: 'Field Notes' }));
        await clickSave();
        await waitFor(() => expect(saveBodies(fetchMock)).toHaveLength(1));
        expect(lastSavedSections(fetchMock)[0].fields[1].config).toEqual({ collections: ['notes'] });

        fireEvent.change(screen.getByLabelText('Field type'), { target: { value: 'terms' } });
        fireEvent.click(screen.getByRole('checkbox', { name: 'Topics' }));
        expect(screen.getByRole('checkbox', { name: 'Topics' })).toBeChecked();
        await clickSave();
        await waitFor(() => expect(saveBodies(fetchMock)).toHaveLength(2));
        expect(lastSavedSections(fetchMock)[0].fields[1].config).toEqual({
            taxonomies: ['topics'],
        });

        fireEvent.change(screen.getByLabelText('Field type'), { target: { value: 'asset' } });
        fireEvent.change(screen.getByLabelText('Default folder'), {
            target: { value: ' images/2026 ' },
        });
        const maxFiles = screen.getByLabelText(/max files/i);
        expect(maxFiles).toHaveValue(1);
        fireEvent.change(maxFiles, { target: { value: '6' } });
        expect(maxFiles).toHaveValue(6);

        await clickSave();
        await waitFor(() => expect(saveBodies(fetchMock)).toHaveLength(3));
        expect(lastSavedSections(fetchMock)[0].fields[1].config).toEqual({
            folder: 'images/2026',
            max_files: 6,
        });

        // Invalid max files drops the key
        fireEvent.change(maxFiles, { target: { value: '0' } });
        await clickSave();
        await waitFor(() => expect(saveBodies(fetchMock)).toHaveLength(4));
        expect(lastSavedSections(fetchMock)[0].fields[1].config).not.toHaveProperty('max_files');
    });

    it('preserves shared config keys when switching compatible types and drops them on incompatible types', async () => {
        const fetchMock = installFetch();
        renderEdit();

        fireEvent.click(tile('summary'));
        fireEvent.change(screen.getByLabelText('Field type'), { target: { value: 'select' } });
        fireEvent.click(screen.getByRole('button', { name: '+ Add option' }));

        // Switching select -> checkboxes keeps shared `options`.
        fireEvent.change(screen.getByLabelText('Field type'), { target: { value: 'checkboxes' } });
        expect(screen.getByLabelText('Option 1 key')).toHaveValue('option_1');

        // Switching checkboxes -> text drops `options`.
        fireEvent.change(screen.getByLabelText('Field type'), { target: { value: 'text' } });
        await clickSave();
        await waitFor(() => expect(saveBodies(fetchMock)).toHaveLength(1));
        expect(lastSavedSections(fetchMock)[0].fields[1].config).toEqual({});
    });

    it('edits a show_when equals condition against sibling fields', async () => {
        const fetchMock = installFetch();
        renderEdit(
            makeSchema({
                sections: [
                    {
                        key: 'main',
                        display: 'Content',
                        placement: 'main',
                        fields: [
                            textField('title', 'Title'),
                            { ...textField('featured', 'Featured'), type: 'toggle' },
                            textField('badge', 'Badge'),
                        ],
                    },
                ],
            }),
        );

        fireEvent.click(tile('badge'));
        const condSwitch = screen.getByLabelText('Conditional visibility');
        expect(condSwitch).toHaveAttribute('aria-checked', 'false');

        fireEvent.click(condSwitch);
        expect(within(tile('badge')).getByText('Conditional')).toBeInTheDocument();
        // Defaults to the first sibling (not itself)
        const target = screen.getByLabelText('Condition target field');
        expect(target).toHaveValue('title');
        expect(within(target).queryByRole('option', { name: /badge/i })).not.toBeInTheDocument();
        expect(screen.getByLabelText('Condition expected value')).toHaveValue('true');

        fireEvent.change(target, { target: { value: 'featured' } });
        fireEvent.change(screen.getByLabelText('Condition expected value'), {
            target: { value: 'false' },
        });

        await clickSave();
        await waitFor(() => expect(saveBodies(fetchMock)).toHaveLength(1));
        expect(lastSavedSections(fetchMock)[0].fields[2].show_when).toEqual({
            equals: { field: 'featured', value: false },
        });

        fireEvent.change(screen.getByLabelText('Condition expected value'), {
            target: { value: 'gold' },
        });
        await clickSave();
        await waitFor(() => expect(saveBodies(fetchMock)).toHaveLength(2));
        expect(lastSavedSections(fetchMock)[0].fields[2].show_when).toEqual({
            equals: { field: 'featured', value: 'gold' },
        });

        fireEvent.click(screen.getByLabelText('Conditional visibility'));
        expect(within(tile('badge')).queryByText('Conditional')).not.toBeInTheDocument();
        expect(screen.queryByLabelText('Condition target field')).not.toBeInTheDocument();
    });

    it('hides conditional visibility when a field has no siblings', () => {
        installFetch();
        renderEdit(
            makeSchema({
                sections: [
                    { key: 'main', display: 'Content', placement: 'main', fields: [textField('title', 'Title')] },
                ],
            }),
        );
        expect(screen.queryByLabelText('Conditional visibility')).not.toBeInTheDocument();
    });

    it('flags reserved block handles in a Global Block schema', () => {
        installFetch();
        renderEdit(
            makeSchema({
                kind: 'block',
                key: 'blocks/callout',
                handle: 'callout',
                namespace: 'blocks',
                title: 'Callout',
                sections: [
                    {
                        key: 'main',
                        display: 'Fields',
                        placement: 'main',
                        fields: [textField('heading', 'Heading'), textField('type', 'Type')],
                    },
                ],
            }),
        );

        expect(screen.getByText('Reserved keys: id, type, enabled')).toBeInTheDocument();
        expect(within(tile('type')).getByText('Reserved handle')).toBeInTheDocument();
        expect(within(tile('heading')).queryByText('Reserved handle')).not.toBeInTheDocument();

        // Renaming the selected field to a reserved handle shows the inspector warning
        fireEvent.change(screen.getByLabelText('Handle'), { target: { value: 'ID' } });
        expect(screen.getByText(/is reserved for the replicator block envelope/i)).toBeInTheDocument();
        expect(within(tile('id')).getByText('Reserved handle')).toBeInTheDocument();
    });

    it('renders a fieldset schema without section controls and hides its own import', () => {
        installFetch();
        renderEdit(
            makeSchema({
                kind: 'fieldset',
                key: 'fieldsets/seo',
                handle: 'seo',
                namespace: 'fieldsets',
                title: 'SEO Metadata',
                sections: [
                    {
                        key: 'main',
                        display: 'Fields',
                        placement: 'main',
                        fields: [textField('meta_title', 'Meta title')],
                    },
                ],
            }),
        );

        expect(screen.getByText('Fieldset Fields')).toBeInTheDocument();
        expect(screen.queryByRole('button', { name: /add section/i })).not.toBeInTheDocument();
        expect(screen.queryByRole('button', { name: 'Move section up' })).not.toBeInTheDocument();
        expect(document.querySelector('[data-import-fieldset="seo"]')).not.toBeInTheDocument();
        expect(document.querySelector('[data-import-fieldset="social"]')).toBeInTheDocument();
    });

    it('hides the import fieldset rail when the only fieldset is the one being edited', () => {
        installFetch();
        const payload = makeEditPayload(
            makeSchema({
                kind: 'fieldset',
                handle: 'seo',
                key: 'fieldsets/seo',
                sections: [{ key: 'main', display: 'Fields', placement: 'main', fields: [] }],
            }),
        );
        payload.fieldsets = [payload.fieldsets[0]];
        renderEdit(undefined, payload);
        expect(screen.queryByText('Import Fieldset')).not.toBeInTheDocument();
    });

    it('saves with the expected etag, clears dirty state and sends the new etag next time', async () => {
        const fetchMock = installFetch();
        renderEdit();

        fireEvent.change(screen.getByLabelText('Schema title'), { target: { value: 'Essay' } });
        await clickSave();

        await waitFor(() => expect(toast.success).toHaveBeenCalledWith('Saved "Article".'));
        expect(saveBodies(fetchMock)[0]).toMatchObject({
            kind: 'blueprint',
            handle: 'article',
            namespace: 'collections/articles',
            title: 'Essay',
            expectedEtag: 'etag-v1',
        });
        expect(screen.queryByText('Unsaved changes')).not.toBeInTheDocument();
        expect(saveButton()).toBeDisabled();

        fireEvent.change(screen.getByLabelText('Schema title'), { target: { value: 'Essay II' } });
        await clickSave();
        await waitFor(() => expect(saveBodies(fetchMock)).toHaveLength(2));
        expect(saveBodies(fetchMock)[1].expectedEtag).toBe('etag-v2');
    });

    it('falls back to a default success toast when the server sends no message', async () => {
        installFetch({ onSave: () => jsonResponse({ ok: true }) });
        renderEdit();

        fireEvent.change(screen.getByLabelText('Schema title'), { target: { value: 'Essay' } });
        await clickSave();
        await waitFor(() => expect(toast.success).toHaveBeenCalledWith('Saved "Essay".'));
    });

    it('maps server validation errors into the diagnostics banner and keeps changes', async () => {
        installFetch({
            onSave: () =>
                jsonResponse(
                    {
                        message: 'Blueprint has 2 errors.',
                        errors: {
                            'sections.0.fields.1.handle': ['Handle "title" is already used.'],
                            'sections.1.key': 'Section key must be snake_case.',
                            ignored: [],
                        },
                    },
                    422,
                ),
        });
        renderEdit();

        fireEvent.change(screen.getByLabelText('Handle'), { target: { value: 'summary' } });
        await clickSave();

        const alert = await screen.findByRole('alert');
        expect(alert).toHaveTextContent('2 schema issues must be resolved before saving');
        expect(alert).toHaveTextContent('sections.0.fields.1.handle');
        expect(alert).toHaveTextContent('Handle "title" is already used.');
        expect(alert).toHaveTextContent('Section key must be snake_case.');
        expect(toast.error).toHaveBeenCalledWith('Blueprint has 2 errors.');
        // Still dirty: nothing was lost
        expect(screen.getByText('Unsaved changes')).toBeInTheDocument();
        expect(saveButton()).toBeEnabled();

        // The YAML tab shows the same errors in its badge and list
        fireEvent.click(screen.getByRole('tab', { name: /yaml/i }));
        expect(screen.getByText('2 errors')).toBeInTheDocument();
    });

    it('reports a generic schema error when a failed save carries no field errors', async () => {
        installFetch({ onSave: () => new Response('oops', { status: 409 }) });
        renderEdit();

        fireEvent.change(screen.getByLabelText('Schema title'), { target: { value: 'Essay' } });
        await clickSave();

        const alert = await screen.findByRole('alert');
        expect(alert).toHaveTextContent('1 schema issue must be resolved before saving');
        expect(alert).toHaveTextContent('schema: Save failed (409).');
        expect(toast.error).toHaveBeenCalledWith('Blueprint validation failed.');
    });

    it('keeps save errors when the preview of the same schema finishes later', async () => {
        const fetchMock = installFetch({ onSave: () => new Response('oops', { status: 409 }) });
        const previews = () =>
            fetchMock.mock.calls.filter(([url]) => String(url) === PREVIEW_URL).length;
        renderEdit();

        fireEvent.change(screen.getByLabelText('Schema title'), { target: { value: 'Essay' } });
        await clickSave();
        await waitFor(() => expect(previews()).toBe(1));
        await act(async () => {});
        expect(screen.getByRole('alert')).toHaveTextContent('schema: Save failed (409).');

        // The next edit is a new schema, so its preview decides again.
        fireEvent.change(screen.getByLabelText('Schema title'), { target: { value: 'Essays' } });
        await waitFor(() => expect(previews()).toBe(2));
        await waitFor(() => expect(screen.queryByRole('alert')).not.toBeInTheDocument());
    });

    it('toasts a network error when saving throws', async () => {
        installFetch({
            onSave: () => {
                throw new TypeError('offline');
            },
        });
        renderEdit();

        fireEvent.change(screen.getByLabelText('Schema title'), { target: { value: 'Essay' } });
        await clickSave();
        await waitFor(() =>
            expect(toast.error).toHaveBeenCalledWith('Network error while saving schema.'),
        );
        expect(screen.getByText('Unsaved changes')).toBeInTheDocument();
    });

    it('saves with Ctrl+S when dirty and says all changes saved when clean', async () => {
        const fetchMock = installFetch();
        renderEdit();

        fireEvent.keyDown(window, { key: 's', ctrlKey: true });
        expect(toast).toHaveBeenCalledWith('All changes saved');
        expect(saveBodies(fetchMock)).toHaveLength(0);

        fireEvent.change(screen.getByLabelText('Schema title'), { target: { value: 'Essay' } });
        await act(async () => {
            fireEvent.keyDown(window, { key: 's', ctrlKey: true });
        });
        await waitFor(() => expect(saveBodies(fetchMock)).toHaveLength(1));
    });

    it('disables save and shows progress while a save is in flight', async () => {
        let release: (r: Response) => void = () => {};
        installFetch({ onSave: () => new Promise<Response>((resolve) => (release = resolve)) });
        renderEdit();

        fireEvent.change(screen.getByLabelText('Schema title'), { target: { value: 'Essay' } });
        await act(async () => {
            fireEvent.click(saveButton());
        });
        expect(screen.getByRole('button', { name: /saving/i })).toBeDisabled();
        expect(screen.getByRole('button', { name: 'Discard' })).toBeDisabled();

        await act(async () => {
            release(jsonResponse({ ok: true, etag: 'etag-v2' }));
        });
        await waitFor(() => expect(saveButton()).toBeDisabled());
        expect(screen.queryByText('Unsaved changes')).not.toBeInTheDocument();
    });

    it('preserves edits typed while a save is in flight and keeps the editor dirty', async () => {
        let release: (r: Response) => void = () => {};
        let callCount = 0;
        const fetchMock = installFetch({
            onSave: () => {
                callCount += 1;
                if (callCount === 1) {
                    return new Promise<Response>((resolve) => (release = resolve));
                }
                return jsonResponse({ ok: true, etag: 'etag-v3' });
            },
        });
        renderEdit();

        fireEvent.change(screen.getByLabelText('Schema title'), { target: { value: 'Essay' } });
        await act(async () => {
            fireEvent.click(saveButton());
        });

        // Type more edits while the first PUT is still in flight.
        fireEvent.change(screen.getByLabelText('Schema title'), {
            target: { value: 'Essay Revised' },
        });

        await act(async () => {
            release(jsonResponse({ ok: true, etag: 'etag-v2' }));
        });

        // In-flight edit survives, editor remains dirty, and the next save uses the fresh etag.
        expect(screen.getByLabelText('Schema title')).toHaveValue('Essay Revised');
        expect(screen.getByText('Unsaved changes')).toBeInTheDocument();
        expect(saveButton()).toBeEnabled();

        await clickSave();
        await waitFor(() => expect(saveBodies(fetchMock)).toHaveLength(2));
        expect(saveBodies(fetchMock)[1]).toMatchObject({
            title: 'Essay Revised',
            expectedEtag: 'etag-v2',
        });
        await waitFor(() => expect(screen.queryByText('Unsaved changes')).not.toBeInTheDocument());
    });

    describe('unsaved changes guard', () => {
        function fireInertiaBefore(url: string) {
            const event = {
                detail: { visit: { url: new URL(url, 'http://localhost') } },
                preventDefault: vi.fn(),
            };
            act(() => {
                for (const cb of routerMock.listeners.get('before') ?? []) {
                    (cb as RouterListener)(event);
                }
            });
            return event;
        }

        it('does not intercept navigation while clean', () => {
            installFetch();
            renderEdit();
            expect(routerMock.listeners.get('before')?.size ?? 0).toBe(0);
        });

        it('blocks browser unload while dirty', () => {
            installFetch();
            renderEdit();
            fireEvent.change(screen.getByLabelText('Schema title'), { target: { value: 'Essay' } });

            const event = new Event('beforeunload', { cancelable: true });
            window.dispatchEvent(event);
            expect(event.defaultPrevented).toBe(true);
        });

        it('intercepts Inertia navigation and lets the editor keep editing', async () => {
            installFetch();
            renderEdit();
            fireEvent.change(screen.getByLabelText('Schema title'), { target: { value: 'Essay' } });

            const event = fireInertiaBefore('/cp/collections/articles');
            expect(event.preventDefault).toHaveBeenCalled();
            const dialog = await screen.findByRole('alertdialog');
            expect(dialog).toHaveTextContent('Leave with unsaved schema changes?');
            expect(dialog).toHaveTextContent('Essay');

            fireEvent.click(within(dialog).getByRole('button', { name: 'Keep Editing' }));
            await waitFor(() => expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument());
            expect(routerMock.visit).not.toHaveBeenCalled();
            expect(screen.getByLabelText('Schema title')).toHaveValue('Essay');
        });

        it('discards and continues to the target URL, bypassing the guard', async () => {
            installFetch();
            renderEdit();
            fireEvent.change(screen.getByLabelText('Schema title'), { target: { value: 'Essay' } });

            fireInertiaBefore('/cp/collections/articles');
            const dialog = await screen.findByRole('alertdialog');
            fireEvent.click(within(dialog).getByRole('button', { name: 'Discard Changes' }));

            expect(routerMock.visit).toHaveBeenCalledWith(
                'http://localhost/cp/collections/articles',
                expect.objectContaining({ onFinish: expect.any(Function) }),
            );
            // While the bypassed visit is in flight, navigation is not intercepted again
            const second = fireInertiaBefore('/cp/collections/articles');
            expect(second.preventDefault).not.toHaveBeenCalled();

            // Once the visit finishes the guard is active again
            const { onFinish } = routerMock.visit.mock.calls[0][1] as { onFinish: () => void };
            onFinish();
            const third = fireInertiaBefore('/cp/assets');
            expect(third.preventDefault).toHaveBeenCalled();
        });

        it('saves then continues with Save & Leave', async () => {
            const fetchMock = installFetch();
            renderEdit();
            fireEvent.change(screen.getByLabelText('Schema title'), { target: { value: 'Essay' } });

            fireInertiaBefore('/cp/collections/articles');
            const dialog = await screen.findByRole('alertdialog');
            await act(async () => {
                fireEvent.click(within(dialog).getByRole('button', { name: /save & leave/i }));
            });

            await waitFor(() =>
                expect(routerMock.visit).toHaveBeenCalledWith(
                    'http://localhost/cp/collections/articles',
                    expect.any(Object),
                ),
            );
            expect(saveBodies(fetchMock)).toHaveLength(1);
        });

        it('stays on the page when Save & Leave fails validation', async () => {
            installFetch({
                onSave: () => jsonResponse({ errors: { title: ['Title is required.'] } }, 422),
            });
            renderEdit();
            fireEvent.change(screen.getByLabelText('Schema title'), { target: { value: '' } });

            fireInertiaBefore('/cp/collections/articles');
            const dialog = await screen.findByRole('alertdialog');
            await act(async () => {
                fireEvent.click(within(dialog).getByRole('button', { name: /save & leave/i }));
            });

            await waitFor(() => expect(toast.error).toHaveBeenCalled());
            expect(routerMock.visit).not.toHaveBeenCalled();
            expect(screen.getByRole('alertdialog')).toBeInTheDocument();
        });
    });

    describe('YAML & JSON Schema preview', () => {
        it('shows the YAML preview with its source path and recompiles when a preview tab opens', async () => {
            const fetchMock = installFetch();
            renderEdit();

            fireEvent.click(screen.getByRole('tab', { name: /yaml/i }));
            expect(screen.getByRole('tab', { name: /yaml/i })).toHaveAttribute('aria-selected', 'true');
            const yaml = screen.getByTestId('blueprint-yaml-preview');
            expect(yaml).toHaveTextContent('handle: article');
            // Source path appears in the top bar and in the preview header
            expect(screen.getAllByText('blueprints/collections/articles/article.yaml')).toHaveLength(2);

            // Opening a preview tab compiles a fresh preview from the current document
            await waitFor(() =>
                expect(fetchMock.mock.calls.some(([url]) => String(url) === PREVIEW_URL)).toBe(true),
            );
            await waitFor(() => expect(screen.getByText('Valid YAML 1.2')).toBeInTheDocument());

            fireEvent.click(screen.getByRole('tab', { name: /json schema/i }));
            expect(screen.getByText('stoke://schemas/blueprints/collections/articles/article')).toBeInTheDocument();
            expect(screen.getByText('Valid Draft 2020-12 Schema')).toBeInTheDocument();

            fireEvent.click(screen.getByRole('tab', { name: /layout/i }));
            expect(tile('title')).toBeInTheDocument();
        });

        it('posts the edited document to the preview endpoint and shows invalid results', async () => {
            const previewBodies: Array<Record<string, unknown>> = [];
            installFetch({
                onPreview: (body) => {
                    previewBodies.push(body);
                    return jsonResponse({
                        valid: false,
                        yaml: 'handle: article\n',
                        jsonSchema: { type: 'object' },
                        errors: [{ path: 'sections.0.fields.0.handle', message: 'Handle is empty.' }],
                    });
                },
            });
            renderEdit();

            fireEvent.change(screen.getByLabelText('Handle'), { target: { value: '' } });
            fireEvent.click(screen.getByRole('tab', { name: /yaml/i }));

            await waitFor(() => expect(screen.getByText('1 error')).toBeInTheDocument());
            expect(screen.getByRole('alert')).toHaveTextContent('Handle is empty.');
            const last = previewBodies[previewBodies.length - 1];
            expect(last).toMatchObject({ kind: 'blueprint', handle: 'article' });
            expect((last.sections as SavedSection[])[0].fields[0].handle).toBe('');
        });

        it('keeps the previous preview when the compile request fails', async () => {
            installFetch({ onPreview: () => new Response('nope', { status: 500 }) });
            renderEdit();

            fireEvent.click(screen.getByRole('tab', { name: /yaml/i }));
            await waitFor(() => expect(screen.getByText('Valid YAML 1.2')).toBeInTheDocument());
            await new Promise((r) => setTimeout(r, 350));
            expect(screen.getByTestId('blueprint-yaml-preview')).toHaveTextContent('title: Article');
            expect(screen.queryByText(/compiling/i)).not.toBeInTheDocument();
        });

        it('recovers from a network failure while compiling', async () => {
            installFetch({
                onPreview: () => {
                    throw new TypeError('offline');
                },
            });
            renderEdit();

            fireEvent.click(screen.getByRole('tab', { name: /yaml/i }));
            await new Promise((r) => setTimeout(r, 350));
            await waitFor(() => expect(screen.queryByText(/compiling/i)).not.toBeInTheDocument());
            expect(screen.getByTestId('blueprint-yaml-preview')).toHaveTextContent('title: Article');
        });

        it('copies the YAML and JSON Schema to the clipboard', async () => {
            installFetch();
            const writeText = vi.fn().mockResolvedValue(undefined);
            Object.defineProperty(navigator, 'clipboard', {
                configurable: true,
                value: { writeText },
            });
            renderEdit();

            fireEvent.click(screen.getByRole('tab', { name: /json schema/i }));
            await act(async () => {
                fireEvent.click(screen.getByRole('button', { name: 'Copy' }));
            });
            expect(writeText).toHaveBeenCalledWith(expect.stringContaining('"type": "object"'));
            expect(toast.success).toHaveBeenCalledWith('Copied to clipboard.');
            expect(screen.getByRole('button', { name: 'Copied' })).toBeInTheDocument();

            writeText.mockRejectedValueOnce(new Error('denied'));
            fireEvent.click(screen.getByRole('tab', { name: /yaml/i }));
            await act(async () => {
                fireEvent.click(screen.getByRole('button', { name: /copied|copy/i }));
            });
            expect(toast.error).toHaveBeenCalledWith('Unable to copy to clipboard.');
        });
    });
});

// ============================================================================
// Blueprints/Index
// ============================================================================

function makeIndexPayload(overrides: Partial<BlueprintsIndexPayload> = {}): BlueprintsIndexPayload {
    return {
        blueprints: [
            {
                key: 'collections/articles/article',
                handle: 'article',
                namespace: 'collections/articles',
                category: 'collection',
                groupLabel: 'Collection · Articles',
                title: 'Long Read',
                fieldCount: 6,
                sectionCount: 2,
                importCount: 1,
                entryCount: 12,
                sourcePath: 'blueprints/collections/articles/article.yaml',
                editUrl: '/cp/blueprints/collections/articles/article',
            },
            {
                key: 'taxonomies/topics/topic',
                handle: 'topic',
                namespace: 'taxonomies/topics',
                category: 'taxonomy',
                groupLabel: 'Taxonomy · Topics',
                title: 'Topic Term',
                fieldCount: 1,
                sectionCount: 1,
                importCount: 0,
                entryCount: 1,
                sourcePath: 'blueprints/taxonomies/topics/topic.yaml',
                editUrl: '/cp/blueprints/taxonomies/topics/topic',
            },
            {
                key: 'globals/footer',
                handle: 'footer',
                namespace: 'globals',
                category: 'global',
                groupLabel: 'Global · Footer',
                title: 'Footer Links',
                fieldCount: 3,
                sectionCount: 1,
                importCount: 2,
                entryCount: 2,
                sourcePath: 'blueprints/globals/footer.yaml',
                editUrl: '/cp/blueprints/globals/footer',
            },
            {
                key: 'forms/contact',
                handle: 'contact',
                namespace: 'forms',
                category: 'other',
                groupLabel: 'Other · Forms',
                title: 'Contact Form',
                fieldCount: 4,
                sectionCount: 1,
                importCount: 0,
                entryCount: 1,
                sourcePath: 'blueprints/forms/contact.yaml',
                editUrl: '/cp/blueprints/forms/contact',
            },
        ],
        fieldsets: [
            {
                key: 'fieldsets/seo',
                kind: 'fieldset',
                handle: 'seo',
                title: 'SEO Metadata',
                description: 'Search engine snippets',
                fieldCount: 3,
                usedByCount: 2,
                sourcePath: 'fieldsets/seo.yaml',
                editUrl: '/cp/blueprints/fieldsets/seo',
            },
        ],
        blocks: [
            {
                key: 'blocks/quote',
                kind: 'block',
                handle: 'quote',
                title: 'Pull Quote',
                description: 'Big italic quote',
                fieldCount: 1,
                usedByCount: 1,
                sourcePath: 'blocks/quote.yaml',
                editUrl: '/cp/blueprints/blocks/quote',
            },
        ],
        namespaces: [
            { value: 'collections/articles', label: 'Collection · Articles', category: 'collection' },
            { value: 'globals', label: 'Globals', category: 'global' },
        ],
        filters: { q: '', kind: 'all' },
        counts: { blueprints: 4, fieldsets: 1, blocks: 1, total: 6 },
        createUrl: '/cp/blueprints',
        ...overrides,
    };
}

function renderIndex(payload: BlueprintsIndexPayload = makeIndexPayload()) {
    mockPageProps = { ...sharedBase, ...payload };
    return render(
        <TooltipProvider>
            <BlueprintsIndexPage />
        </TooltipProvider>,
    );
}

function blueprintRowTitles(): string[] {
    const table = screen.queryByRole('table');
    if (!table) return [];
    return within(table)
        .getAllByRole('row')
        .slice(1)
        .map((row) => within(row).getAllByRole('link')[0].querySelector('.font-semibold')?.textContent ?? '');
}

describe('Blueprints/Index', () => {
    const originalFetch = globalThis.fetch;

    beforeEach(() => {
        vi.mocked(toast.success).mockClear();
        routerMock.visit.mockClear();
    });

    afterEach(() => {
        globalThis.fetch = originalFetch;
    });

    it('lists blueprints with counts, scope, schema and usage wording per category', () => {
        renderIndex();

        expect(blueprintRowTitles()).toEqual(['Long Read', 'Topic Term', 'Footer Links', 'Contact Form']);
        expect(screen.getByText('4 schemas')).toBeInTheDocument();

        const rows = within(screen.getByRole('table')).getAllByRole('row').slice(1);
        expect(rows[0]).toHaveTextContent('Collection · Articles');
        expect(rows[0]).toHaveTextContent('6 fields');
        expect(rows[0]).toHaveTextContent('2 sections');
        expect(rows[0]).toHaveTextContent('+1 import');
        expect(rows[0]).toHaveTextContent('12 entries');
        expect(within(rows[0]).getAllByRole('link')[0]).toHaveAttribute(
            'href',
            '/cp/blueprints/collections/articles/article',
        );

        expect(rows[1]).toHaveTextContent('1 field');
        expect(rows[1]).toHaveTextContent('1 section');
        expect(rows[1]).toHaveTextContent('1 term');
        expect(rows[1]).not.toHaveTextContent('import');

        expect(rows[2]).toHaveTextContent('+2 imports');
        expect(rows[2]).toHaveTextContent('2 sets');

        expect(rows[3]).toHaveTextContent('1 entry');

        expect(screen.getByText('SEO Metadata')).toBeInTheDocument();
        expect(screen.getByText('import: seo')).toBeInTheDocument();
        expect(screen.getByText(/3 fields · Imported by 2 schemas/)).toBeInTheDocument();
        expect(screen.getByText(/1 field · Used in 1 blueprint$/)).toBeInTheDocument();
    });

    it('filters by kind pills', () => {
        renderIndex();

        fireEvent.click(screen.getByRole('button', { name: 'Collections' }));
        expect(screen.getByRole('button', { name: 'Collections' })).toHaveAttribute('aria-pressed', 'true');
        expect(blueprintRowTitles()).toEqual(['Long Read']);
        expect(screen.getByText('1 schema')).toBeInTheDocument();
        expect(screen.queryByText('Reusable Fieldsets')).not.toBeInTheDocument();
        expect(screen.queryByText('Global Blocks')).not.toBeInTheDocument();

        fireEvent.click(screen.getByRole('button', { name: 'Taxonomies' }));
        expect(blueprintRowTitles()).toEqual(['Topic Term']);

        fireEvent.click(screen.getByRole('button', { name: 'Globals' }));
        expect(blueprintRowTitles()).toEqual(['Footer Links']);

        fireEvent.click(screen.getByRole('button', { name: 'Fieldsets' }));
        expect(screen.queryByText('Content Blueprints')).not.toBeInTheDocument();
        expect(screen.getByText('Reusable Fieldsets')).toBeInTheDocument();
        expect(screen.queryByText('Global Blocks')).not.toBeInTheDocument();

        fireEvent.click(screen.getByRole('button', { name: 'Blocks' }));
        expect(screen.queryByText('Reusable Fieldsets')).not.toBeInTheDocument();
        expect(screen.getByText('Pull Quote')).toBeInTheDocument();

        fireEvent.click(screen.getByRole('button', { name: 'All' }));
        expect(blueprintRowTitles()).toHaveLength(4);
    });

    it('honours the initial kind and query filters from the server', () => {
        renderIndex(makeIndexPayload({ filters: { q: 'footer', kind: 'globals' } }));
        expect(screen.getByLabelText('Search blueprints')).toHaveValue('footer');
        expect(screen.getByRole('button', { name: 'Globals' })).toHaveAttribute('aria-pressed', 'true');
        expect(blueprintRowTitles()).toEqual(['Footer Links']);
    });

    it('searches across title, handle, namespace, group label and descriptions', () => {
        renderIndex();
        const search = screen.getByLabelText('Search blueprints');

        fireEvent.change(search, { target: { value: 'TOPIC' } });
        expect(blueprintRowTitles()).toEqual(['Topic Term']);

        fireEvent.change(search, { target: { value: 'contact' } });
        expect(blueprintRowTitles()).toEqual(['Contact Form']);

        fireEvent.change(search, { target: { value: 'collections/articles' } });
        expect(blueprintRowTitles()).toEqual(['Long Read']);

        fireEvent.change(search, { target: { value: 'Global · Footer' } });
        expect(blueprintRowTitles()).toEqual(['Footer Links']);

        // Description matches for fieldsets and blocks
        fireEvent.change(search, { target: { value: 'snippets' } });
        expect(screen.getByText('No matching blueprints')).toBeInTheDocument();
        expect(screen.getByText('SEO Metadata')).toBeInTheDocument();
        expect(screen.queryByText('Pull Quote')).not.toBeInTheDocument();
        expect(screen.getByText(/no global blocks yet/i)).toBeInTheDocument();

        fireEvent.change(search, { target: { value: 'italic' } });
        expect(screen.getByText('Pull Quote')).toBeInTheDocument();
        expect(screen.getByText(/no reusable fieldsets yet/i)).toBeInTheDocument();

        fireEvent.change(search, { target: { value: '   ' } });
        expect(blueprintRowTitles()).toHaveLength(4);
    });

    it('shows empty states when nothing exists', () => {
        renderIndex(
            makeIndexPayload({
                blueprints: [],
                fieldsets: [],
                blocks: [],
                namespaces: [],
                counts: { blueprints: 0, fieldsets: 0, blocks: 0, total: 0 },
            }),
        );
        expect(screen.getByText('No matching blueprints')).toBeInTheDocument();
        expect(screen.getByText('0 schemas')).toBeInTheDocument();
        expect(screen.getByText(/no reusable fieldsets yet/i)).toBeInTheDocument();
        expect(screen.getByText(/no global blocks yet/i)).toBeInTheDocument();
    });

    describe('create dialog', () => {
        function installCreateFetch(response: () => Response | Promise<Response>) {
            const fetchMock = vi.fn(async () => response());
            globalThis.fetch = fetchMock as unknown as typeof fetch;
            return fetchMock;
        }

        function postedBody(fetchMock: ReturnType<typeof installCreateFetch>) {
            const calls = fetchMock.mock.calls as unknown as Array<[RequestInfo, RequestInit]>;
            return JSON.parse(String(calls[0][1].body)) as Record<string, unknown>;
        }

        it('creates a blueprint with an auto-derived handle and opens the builder', async () => {
            const fetchMock = installCreateFetch(() =>
                jsonResponse({ ok: true, editUrl: '/cp/blueprints/globals/field_journal', message: 'Created.' }),
            );
            renderIndex();

            fireEvent.click(screen.getByRole('button', { name: 'New Blueprint' }));
            const dialog = await screen.findByRole('dialog');
            expect(within(dialog).getByRole('heading', { name: 'New Blueprint' })).toBeInTheDocument();

            fireEvent.change(within(dialog).getByLabelText('Namespace'), { target: { value: 'globals' } });
            fireEvent.change(within(dialog).getByLabelText('Title'), {
                target: { value: '  Field Journal!  ' },
            });
            expect(within(dialog).getByLabelText('Handle')).toHaveValue('field_journal');
            expect(within(dialog).getByText('blueprints/globals/field_journal.yaml')).toBeInTheDocument();
            fireEvent.change(within(dialog).getByLabelText('Description (optional)'), {
                target: { value: ' Weekly notes ' },
            });

            await act(async () => {
                fireEvent.click(within(dialog).getByRole('button', { name: 'Create & open builder' }));
            });

            await waitFor(() =>
                expect(routerMock.visit).toHaveBeenCalledWith('/cp/blueprints/globals/field_journal'),
            );
            expect(fetchMock).toHaveBeenCalledWith('/cp/blueprints', expect.objectContaining({ method: 'POST' }));
            expect(postedBody(fetchMock)).toEqual({
                kind: 'blueprint',
                namespace: 'globals',
                handle: 'field_journal',
                title: 'Field Journal!',
                description: 'Weekly notes',
            });
            expect(toast.success).toHaveBeenCalledWith('Created.');
            await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument());
        });

        it('keeps a hand-typed handle when the title changes afterwards', async () => {
            const fetchMock = installCreateFetch(() =>
                jsonResponse({ ok: true, editUrl: '/cp/blueprints/fieldsets/og' }),
            );
            renderIndex();

            fireEvent.click(screen.getByRole('button', { name: 'New Fieldset' }));
            const dialog = await screen.findByRole('dialog');
            expect(within(dialog).getByRole('heading', { name: 'New Fieldset' })).toBeInTheDocument();
            expect(within(dialog).queryByLabelText('Namespace')).not.toBeInTheDocument();
            expect(within(dialog).getByText('fieldsets/handle.yaml')).toBeInTheDocument();

            fireEvent.change(within(dialog).getByLabelText('Handle'), { target: { value: 'OG' } });
            fireEvent.change(within(dialog).getByLabelText('Title'), {
                target: { value: 'Open Graph Cards' },
            });
            expect(within(dialog).getByLabelText('Handle')).toHaveValue('og');
            expect(within(dialog).getByText('fieldsets/og.yaml')).toBeInTheDocument();

            await act(async () => {
                fireEvent.click(within(dialog).getByRole('button', { name: 'Create & open builder' }));
            });
            await waitFor(() => expect(routerMock.visit).toHaveBeenCalledWith('/cp/blueprints/fieldsets/og'));
            expect(postedBody(fetchMock)).toEqual({ kind: 'fieldset', handle: 'og', title: 'Open Graph Cards' });
            expect(toast.success).toHaveBeenCalledWith('Created "Open Graph Cards".');
        });

        it('switches kind inside the dialog to a Global Block', async () => {
            const fetchMock = installCreateFetch(() =>
                jsonResponse({ ok: true, editUrl: '/cp/blueprints/blocks/testimonial' }),
            );
            renderIndex();

            fireEvent.click(screen.getByRole('button', { name: 'New Block' }));
            let dialog = await screen.findByRole('dialog');
            expect(within(dialog).getByRole('heading', { name: 'New Global Block' })).toBeInTheDocument();
            expect(within(dialog).getByLabelText('Title')).toHaveAttribute(
                'placeholder',
                'e.g. Testimonial Quote',
            );

            fireEvent.click(within(dialog).getByRole('button', { name: 'Blueprint' }));
            expect(within(dialog).getByLabelText('Namespace')).toBeInTheDocument();
            expect(within(dialog).getByLabelText('Title')).toHaveAttribute('placeholder', 'e.g. Essay');

            fireEvent.click(within(dialog).getByRole('button', { name: 'Fieldset' }));
            expect(within(dialog).getByLabelText('Title')).toHaveAttribute(
                'placeholder',
                'e.g. Social Metadata',
            );

            fireEvent.click(within(dialog).getByRole('button', { name: 'Global Block' }));
            dialog = screen.getByRole('dialog');
            fireEvent.change(within(dialog).getByLabelText('Title'), { target: { value: 'Testimonial' } });
            expect(within(dialog).getByText('blocks/testimonial.yaml')).toBeInTheDocument();

            await act(async () => {
                fireEvent.click(within(dialog).getByRole('button', { name: 'Create & open builder' }));
            });
            await waitFor(() => expect(routerMock.visit).toHaveBeenCalled());
            expect(postedBody(fetchMock)).toMatchObject({ kind: 'block', handle: 'testimonial' });
            expect(postedBody(fetchMock)).not.toHaveProperty('namespace');
        });

        it('requires a title and handle before posting', async () => {
            const fetchMock = installCreateFetch(() => jsonResponse({}));
            renderIndex();

            fireEvent.click(screen.getByRole('button', { name: 'New Blueprint' }));
            const dialog = await screen.findByRole('dialog');

            await act(async () => {
                fireEvent.click(within(dialog).getByRole('button', { name: 'Create & open builder' }));
            });
            expect(within(dialog).getByText('Enter both a title and a snake_case handle.')).toBeInTheDocument();

            // A title that slugifies to nothing is also rejected
            fireEvent.change(within(dialog).getByLabelText('Title'), { target: { value: '!!!' } });
            await act(async () => {
                fireEvent.click(within(dialog).getByRole('button', { name: 'Create & open builder' }));
            });
            expect(within(dialog).getByText('Enter both a title and a snake_case handle.')).toBeInTheDocument();
            expect(fetchMock).not.toHaveBeenCalled();
        });

        it('falls back to slugifying the title when a typed handle is cleared', async () => {
            const fetchMock = installCreateFetch(() =>
                jsonResponse({ ok: true, editUrl: '/cp/blueprints/collections/articles/essay' }),
            );
            renderIndex();

            fireEvent.click(screen.getByRole('button', { name: 'New Blueprint' }));
            const dialog = await screen.findByRole('dialog');
            fireEvent.change(within(dialog).getByLabelText('Handle'), { target: { value: 'x' } });
            fireEvent.change(within(dialog).getByLabelText('Handle'), { target: { value: '' } });
            fireEvent.change(within(dialog).getByLabelText('Title'), { target: { value: 'Essay' } });
            expect(within(dialog).getByLabelText('Handle')).toHaveValue('');

            await act(async () => {
                fireEvent.click(within(dialog).getByRole('button', { name: 'Create & open builder' }));
            });
            await waitFor(() => expect(routerMock.visit).toHaveBeenCalled());
            expect(postedBody(fetchMock)).toMatchObject({
                handle: 'essay',
                namespace: 'collections/articles',
            });
        });

        it('shows the server error message and keeps the dialog open', async () => {
            installCreateFetch(() =>
                jsonResponse({ ok: false, message: 'A blueprint named "essay" already exists.' }, 422),
            );
            renderIndex();

            fireEvent.click(screen.getByRole('button', { name: 'New Blueprint' }));
            const dialog = await screen.findByRole('dialog');
            fireEvent.change(within(dialog).getByLabelText('Title'), { target: { value: 'Essay' } });
            await act(async () => {
                fireEvent.click(within(dialog).getByRole('button', { name: 'Create & open builder' }));
            });

            expect(
                await within(dialog).findByText('A blueprint named "essay" already exists.'),
            ).toBeInTheDocument();
            expect(routerMock.visit).not.toHaveBeenCalled();
            expect(screen.getByRole('dialog')).toBeInTheDocument();
        });

        it('reports a status-coded error when the response has no edit URL or message', async () => {
            installCreateFetch(() => new Response('not json', { status: 500 }));
            renderIndex();

            fireEvent.click(screen.getByRole('button', { name: 'New Blueprint' }));
            const dialog = await screen.findByRole('dialog');
            fireEvent.change(within(dialog).getByLabelText('Title'), { target: { value: 'Essay' } });
            await act(async () => {
                fireEvent.click(within(dialog).getByRole('button', { name: 'Create & open builder' }));
            });
            expect(await within(dialog).findByText('Could not create schema (500).')).toBeInTheDocument();
        });

        it('reports a network error', async () => {
            installCreateFetch(() => {
                throw new TypeError('offline');
            });
            renderIndex();

            fireEvent.click(screen.getByRole('button', { name: 'New Blueprint' }));
            const dialog = await screen.findByRole('dialog');
            fireEvent.change(within(dialog).getByLabelText('Title'), { target: { value: 'Essay' } });
            await act(async () => {
                fireEvent.click(within(dialog).getByRole('button', { name: 'Create & open builder' }));
            });
            expect(
                await within(dialog).findByText('Network error while creating schema.'),
            ).toBeInTheDocument();
            expect(within(dialog).getByRole('button', { name: 'Create & open builder' })).toBeEnabled();
        });

        it('cancels and resets the form when reopened', async () => {
            installCreateFetch(() => jsonResponse({}));
            renderIndex();

            fireEvent.click(screen.getByRole('button', { name: 'New Blueprint' }));
            let dialog = await screen.findByRole('dialog');
            fireEvent.change(within(dialog).getByLabelText('Title'), { target: { value: 'Draft' } });
            fireEvent.click(within(dialog).getByRole('button', { name: 'Cancel' }));
            await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument());

            fireEvent.click(screen.getByRole('button', { name: 'New Blueprint' }));
            dialog = await screen.findByRole('dialog');
            expect(within(dialog).getByLabelText('Title')).toHaveValue('');
            expect(within(dialog).getByLabelText('Handle')).toHaveValue('');
        });
    });
});
