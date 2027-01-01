import * as React from 'react';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { useForm } from 'react-hook-form';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { BlueprintForm } from '@/components/fields/BlueprintForm';
import { CheckboxesField } from '@/components/fields/CheckboxesField';
import { CodeField } from '@/components/fields/CodeField';
import { ColorField } from '@/components/fields/ColorField';
import { DateField } from '@/components/fields/DateField';
import { EntriesRelationField } from '@/components/fields/EntriesRelationField';
import { gridSpanClassForWidth } from '@/components/fields/FieldRenderer';
import { GroupField } from '@/components/fields/GroupField';
import { LinkField } from '@/components/fields/LinkField';
import { MarkdownField } from '@/components/fields/MarkdownField';
import { NumberField } from '@/components/fields/NumberField';
import { SelectField } from '@/components/fields/SelectField';
import { SlugField } from '@/components/fields/SlugField';
import { TermsRelationField } from '@/components/fields/TermsRelationField';
import { TextareaField } from '@/components/fields/TextareaField';
import { TextField } from '@/components/fields/TextField';
import { ToggleField } from '@/components/fields/ToggleField';
import { TooltipProvider } from '@/components/ui/tooltip';
import EntriesIndex from '@/pages/Entries/Index';
import TaxonomiesIndex from '@/pages/Taxonomies/Index';
import type {
    CollectionEntryRow,
    CollectionMeta,
    ElementSummary,
    EntryFormValues,
    ResolvedBlueprintDef,
    TaxonomyMeta,
    TaxonomyTermRow,
    TermSummary,
} from '@/types/blueprint';
import type { SharedPageProps } from '@/types/inertia';

const mockGet = vi.fn();
const mockPost = vi.fn();
const mockVisit = vi.fn();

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
        collections: [{ handle: 'articles', title: 'Articles', entryCount: 4 }],
        taxonomies: [{ handle: 'tags', title: 'Tags', termCount: 3 }],
        globals: [],
        navigationsCount: 1,
        assetsCount: 10,
        git: { enabled: true, branch: 'main', ahead: 0, syncedLabel: 'synced' },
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
    aiPendingCount: 2,
    errors: {},
};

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
    }: {
        href: string;
        children: React.ReactNode;
        [key: string]: unknown;
    }) => (
        <a href={href} {...rest}>
            {children}
        </a>
    ),
    usePage: () => ({ props: sharedProps, flash: {} }),
    router: {
        get: (...args: unknown[]) => mockGet(...args),
        post: (...args: unknown[]) => mockPost(...args),
        visit: (...args: unknown[]) => mockVisit(...args),
        reload: vi.fn(),
        on: () => () => {},
    },
}));

describe('T4.6 BlueprintForm — 12-column grid, section tabs & conditional visibility', () => {
    it('maps all 6 Blueprint field widths to responsive 12-column spans', () => {
        expect(gridSpanClassForWidth(25)).toBe('col-span-12 md:col-span-3');
        expect(gridSpanClassForWidth(33)).toBe('col-span-12 md:col-span-4');
        expect(gridSpanClassForWidth(50)).toBe('col-span-12 md:col-span-6');
        expect(gridSpanClassForWidth(66)).toBe('col-span-12 md:col-span-8');
        expect(gridSpanClassForWidth(75)).toBe('col-span-12 md:col-span-9');
        expect(gridSpanClassForWidth(100)).toBe('col-span-12');
    });

    it('renders horizontal section tabs with per-tab error badges and reactive show_when visibility', async () => {
        const blueprint: ResolvedBlueprintDef = {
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
                        { handle: 'featured', display: 'Featured', type: 'toggle', width: 50 },
                        {
                            handle: 'callout',
                            display: 'Featured Callout',
                            type: 'text',
                            width: 50,
                            show_when: { truthy: { field: 'featured' } },
                        },
                    ],
                },
                {
                    key: 'seo',
                    display: 'SEO',
                    placement: 'main',
                    fields: [{ handle: 'meta_title', display: 'Meta Title', type: 'text' }],
                },
            ],
        };

        function Harness() {
            const form = useForm<EntryFormValues>({
                defaultValues: {
                    slug: 'test',
                    status: 'draft',
                    publishedAt: null,
                    blueprint: 'article',
                    site: 'default',
                    originId: null,
                    data: { featured: false, callout: '', meta_title: '' },
                    bodyMarkdown: '',
                },
            });

            React.useEffect(() => {
                form.setError('data.meta_title', {
                    type: 'server',
                    message: 'Meta title is too long.',
                });
            }, [form]);

            return <BlueprintForm blueprint={blueprint} form={form} placement="main" />;
        }

        render(<Harness />);

        // SEO tab error badge displays 1 while viewing Content tab
        expect(await screen.findByTestId('tab-error-badge-seo')).toHaveTextContent('1');

        // Conditional callout hidden initially
        expect(screen.queryByLabelText(/Featured Callout/i)).not.toBeInTheDocument();

        // Toggling Featured reveals the conditional field immediately
        fireEvent.click(screen.getByRole('switch'));
        expect(await screen.findByLabelText(/Featured Callout/i)).toBeInTheDocument();

        // Switching to SEO tab renders the server error message inline
        fireEvent.click(screen.getByRole('tab', { name: /SEO/i }));
        expect(await screen.findByText('Meta title is too long.')).toBeInTheDocument();
    });
});

describe('T4.7 All 15 Core Field Components', () => {
    const originalFetch = globalThis.fetch;

    beforeEach(() => {
        mockGet.mockReset();
        mockPost.mockReset();
        mockVisit.mockReset();
    });

    afterEach(() => {
        globalThis.fetch = originalFetch;
    });

    it('renders TextField, TextareaField, NumberField, ToggleField, SelectField, and CheckboxesField', () => {
        const onText = vi.fn();
        const onArea = vi.fn();
        const onNum = vi.fn();
        const onToggle = vi.fn();
        const onSelect = vi.fn();
        const onChecks = vi.fn();

        render(
            <div>
                <TextField
                    field={{
                        handle: 'headline',
                        display: 'Headline',
                        type: 'text',
                        validate: [{ rule: 'max_length', value: 60 }],
                    }}
                    name="data.headline"
                    id="f-headline"
                    value="Hello"
                    onChange={onText}
                />
                <TextareaField
                    field={{
                        handle: 'summary',
                        display: 'Summary',
                        type: 'textarea',
                        validate: [{ rule: 'max_length', value: 160 }],
                    }}
                    name="data.summary"
                    id="f-summary"
                    value="Intro"
                    onChange={onArea}
                />
                <NumberField
                    field={{ handle: 'order', display: 'Order', type: 'number' }}
                    name="data.order"
                    id="f-order"
                    value={5}
                    onChange={onNum}
                />
                <ToggleField
                    field={{ handle: 'noindex', display: 'Hide from search', type: 'toggle' }}
                    name="data.noindex"
                    id="f-noindex"
                    value={false}
                    onChange={onToggle}
                />
                <SelectField
                    field={{
                        handle: 'topics',
                        display: 'Topics',
                        type: 'select',
                        isMultiple: true,
                        config: {
                            options: [
                                { value: 'rust', label: 'Rust' },
                                { value: 'cms', label: 'CMS' },
                            ],
                        },
                    }}
                    name="data.topics"
                    id="f-topics"
                    value={['rust']}
                    onChange={onSelect}
                />
                <CheckboxesField
                    field={{
                        handle: 'channels',
                        display: 'Channels',
                        type: 'checkboxes',
                        config: {
                            options: [
                                { value: 'rss', label: 'RSS Feed' },
                                { value: 'newsletter', label: 'Newsletter' },
                            ],
                        },
                    }}
                    name="data.channels"
                    id="f-channels"
                    value={['rss']}
                    onChange={onChecks}
                />
            </div>,
        );

        expect(screen.getByText('5 / 60')).toBeInTheDocument();
        fireEvent.change(screen.getByLabelText('Headline'), { target: { value: 'Updated' } });
        expect(onText).toHaveBeenCalledWith('Updated');

        fireEvent.change(screen.getByLabelText('Summary'), { target: { value: 'New summary' } });
        expect(onArea).toHaveBeenCalledWith('New summary');

        fireEvent.change(screen.getByLabelText('Order'), { target: { value: '12' } });
        expect(onNum).toHaveBeenCalledWith(12);
        fireEvent.change(screen.getByLabelText('Order'), { target: { value: '' } });
        expect(onNum).toHaveBeenCalledWith(null);

        fireEvent.click(screen.getByRole('switch'));
        expect(onToggle).toHaveBeenCalledWith(true);

        // Multi-select chip removal
        fireEvent.click(screen.getByRole('button', { name: 'Remove Rust' }));
        expect(onSelect).toHaveBeenCalledWith([]);

        // Checkboxes toggle
        fireEvent.click(screen.getByRole('checkbox', { name: 'Newsletter' }));
        expect(onChecks).toHaveBeenCalledWith(['rss', 'newsletter']);
    });

    it('renders SlugField auto-sync/lock, MarkdownField preview/shortcuts, CodeField Tab indent, ColorField presets, DateField, and LinkField', () => {
        const onSlug = vi.fn();
        const onMd = vi.fn();
        const onCode = vi.fn();
        const onColor = vi.fn();
        const onDate = vi.fn();
        const onLink = vi.fn();

        const { rerender } = render(
            <div>
                <SlugField
                    field={{ handle: 'slug', display: 'Slug', type: 'slug', config: { from: 'title' } }}
                    name="slug"
                    id="f-slug"
                    value=""
                    onChange={onSlug}
                    rootData={{ title: 'First Title' }}
                    context={{ site: 'default', routePattern: '/blog/{slug}' }}
                    initialLocked={false}
                />
                <MarkdownField
                    field={{ handle: 'body', display: 'Body', type: 'markdown' }}
                    name="data.body"
                    id="f-md"
                    value="Hello [bad](javascript:alert(1)) [backslash](/\evil.example) [hostless](https://) [good](https://example.com/docs) **world**"
                    onChange={onMd}
                />
                <CodeField
                    field={{ handle: 'snippet', display: 'Snippet', type: 'code', config: { language: 'rust' } }}
                    name="data.snippet"
                    id="f-code"
                    value="fn main() {}"
                    onChange={onCode}
                />
                <ColorField
                    field={{ handle: 'accent', display: 'Accent', type: 'color' }}
                    name="data.accent"
                    id="f-color"
                    value="#C84E1D"
                    onChange={onColor}
                    context={{ site: 'default', colorPresets: ['#C84E1D', '#047857'] }}
                />
                <DateField
                    field={{ handle: 'date', display: 'Publish Date', type: 'date' }}
                    name="data.date"
                    id="f-date"
                    value="2027-01-06"
                    onChange={onDate}
                />
                <LinkField
                    field={{ handle: 'cta', display: 'CTA Link', type: 'link' }}
                    name="data.cta"
                    id="f-cta"
                    value={{ kind: 'url', url: 'javascript:alert(1)', label: 'Click' }}
                    onChange={onLink}
                />
            </div>,
        );

        // Slug auto-syncs when rootData.title changes while unlocked
        rerender(
            <div>
                <SlugField
                    field={{ handle: 'slug', display: 'Slug', type: 'slug', config: { from: 'title' } }}
                    name="slug"
                    id="f-slug"
                    value=""
                    onChange={onSlug}
                    rootData={{ title: 'Zero-JS Flat Files!' }}
                    context={{ site: 'default', routePattern: '/blog/{slug}' }}
                    initialLocked={false}
                />
                <MarkdownField
                    field={{ handle: 'body', display: 'Body', type: 'markdown' }}
                    name="data.body"
                    id="f-md"
                    value="Hello [bad](javascript:alert(1)) [backslash](/\evil.example) [hostless](https://) [good](https://example.com/docs) **world**"
                    onChange={onMd}
                />
                <CodeField
                    field={{ handle: 'snippet', display: 'Snippet', type: 'code', config: { language: 'rust' } }}
                    name="data.snippet"
                    id="f-code"
                    value="fn main() {}"
                    onChange={onCode}
                />
                <ColorField
                    field={{ handle: 'accent', display: 'Accent', type: 'color' }}
                    name="data.accent"
                    id="f-color"
                    value="#C84E1D"
                    onChange={onColor}
                    context={{ site: 'default', colorPresets: ['#C84E1D', '#047857'] }}
                />
                <DateField
                    field={{ handle: 'date', display: 'Publish Date', type: 'date' }}
                    name="data.date"
                    id="f-date"
                    value="2027-01-06"
                    onChange={onDate}
                />
                <LinkField
                    field={{ handle: 'cta', display: 'CTA Link', type: 'link' }}
                    name="data.cta"
                    id="f-cta"
                    value={{ kind: 'url', url: 'javascript:alert(1)', label: 'Click' }}
                    onChange={onLink}
                />
            </div>,
        );
        expect(onSlug).toHaveBeenCalledWith('zero-js-flat-files');

        // Markdown safe preview strips unsafe javascript:, /\evil.example, and hostless hrefs
        fireEvent.click(screen.getByRole('button', { name: /Preview/i }));
        expect(screen.getByText('world').tagName).toBe('STRONG');
        expect(screen.queryByRole('link', { name: 'bad' })).not.toBeInTheDocument();
        expect(screen.queryByRole('link', { name: 'backslash' })).not.toBeInTheDocument();
        expect(screen.queryByRole('link', { name: 'hostless' })).not.toBeInTheDocument();
        expect(screen.getByRole('link', { name: 'good' })).toHaveAttribute(
            'href',
            'https://example.com/docs',
        );

        // CodeField Tab inserts 2 spaces
        const codeArea = screen.getByLabelText('Snippet') as HTMLTextAreaElement;
        codeArea.setSelectionRange(0, 0);
        fireEvent.keyDown(codeArea, { key: 'Tab' });
        expect(onCode).toHaveBeenCalledWith('  fn main() {}');

        // ColorField preset swatch popover click & WCAG contrast pill
        fireEvent.click(screen.getByRole('button', { name: 'Choose Accent swatch' }));
        fireEvent.click(screen.getByRole('button', { name: 'Select color #047857' }));
        expect(onColor).toHaveBeenCalledWith('#047857');
        expect(screen.getByText(/AA/)).toBeInTheDocument();

        // DateField clear button
        fireEvent.click(screen.getByRole('button', { name: 'Clear Publish Date' }));
        expect(onDate).toHaveBeenCalledWith(null);

        // LinkField blocks javascript: scheme with warning and supports Email tab switch
        expect(screen.getByText(/must start with https:\/\/, http:\/\/, or \//i)).toBeInTheDocument();
        fireEvent.click(screen.getByRole('button', { name: 'Email' }));
        expect(onLink).toHaveBeenCalledWith({
            kind: 'email',
            email: '',
            label: 'Click',
            new_tab: false,
        });
    });

    it('renders GroupField two-scope visibility, EntriesRelationField slideout trigger, and TermsRelationField inline creation', async () => {
        const onGroup = vi.fn();
        const onEntries = vi.fn();
        const onOpenSlideout = vi.fn();
        const onTerms = vi.fn();
        const onTermSummaryUpdated = vi.fn();

        const authorSummary: ElementSummary = {
            id: 'elena-1',
            title: 'Elena Vance',
            subtitle: 'Staff Writer',
            slug: 'elena-vance',
            collection: 'authors',
            collectionTitle: 'Authors',
            blueprint: 'author',
            blueprintTitle: 'Author',
            status: 'published',
            initials: 'EV',
            editUrl: '/cp/collections/authors/entries/elena-1',
            jsonUrl: '/cp/collections/authors/entries/elena-1',
        };
        const rustTerm: TermSummary = {
            id: 'rust',
            slug: 'rust',
            title: 'Rust',
            taxonomy: 'tags',
            taxonomyTitle: 'Tags',
            entryCount: 4,
        };

        globalThis.fetch = vi.fn().mockResolvedValue({
            ok: true,
            json: async () => ({
                ok: true,
                term: {
                    id: 'flat-files',
                    slug: 'flat-files',
                    title: 'Flat Files',
                    taxonomy: 'tags',
                    taxonomyTitle: 'Tags',
                    entryCount: 0,
                },
            }),
        }) as unknown as typeof fetch;

        render(
            <div>
                <GroupField
                    field={{
                        handle: 'callout',
                        display: 'Callout',
                        type: 'group',
                        fields: [
                            { handle: 'tone', display: 'Tone', type: 'text', width: 50 },
                            {
                                handle: 'banner_note',
                                display: 'Banner Note',
                                type: 'text',
                                width: 50,
                                show_when: {
                                    all: {
                                        conditions: [
                                            { equals: { field: 'tone', value: 'warning' } },
                                            { truthy: { field: 'root.allow_banners' } },
                                        ],
                                    },
                                },
                            },
                        ],
                    }}
                    name="data.callout"
                    id="f-group"
                    value={{ tone: 'warning', banner_note: 'Careful' }}
                    onChange={onGroup}
                    rootData={{ allow_banners: true }}
                />
                <EntriesRelationField
                    field={{
                        handle: 'author',
                        display: 'Author',
                        type: 'entries',
                        isMultiple: false,
                        config: { collections: ['authors'], max_items: 1 },
                    }}
                    name="data.author"
                    id="f-author"
                    value="elena-1"
                    onChange={onEntries}
                    context={{
                        site: 'default',
                        entriesByRef: { 'elena-1': authorSummary },
                        onOpenEntrySlideout: onOpenSlideout,
                    }}
                />
                <TermsRelationField
                    field={{
                        handle: 'tags',
                        display: 'Tags',
                        type: 'terms',
                        isMultiple: true,
                        config: { taxonomy: 'tags' },
                    }}
                    name="data.tags"
                    id="f-tags"
                    value={['rust']}
                    onChange={onTerms}
                    context={{
                        site: 'default',
                        termsByRef: { rust: rustTerm },
                        onTermSummaryUpdated,
                    }}
                />
            </div>,
        );

        // Two-scope group field displays nested Banner Note
        expect(screen.getByLabelText('Banner Note')).toHaveValue('Careful');

        // EntriesRelationField renders ElementCard for max_items: 1 and opens Slideout on click
        fireEvent.click(screen.getByRole('button', { name: 'Edit Elena Vance in slideout' }));
        expect(onOpenSlideout).toHaveBeenCalledWith(authorSummary);

        // TermsRelationField renders existing pill and creates a new term inline inside its Popover
        expect(screen.getByText('Rust')).toBeInTheDocument();
        fireEvent.click(screen.getByRole('button', { name: 'Tags' }));
        const tagInput = await screen.findByPlaceholderText('Search or create tags…');
        fireEvent.change(tagInput, { target: { value: 'Flat Files' } });
        fireEvent.click(await screen.findByText(/Create “Flat Files”/i));

        await waitFor(() => {
            expect(onTerms).toHaveBeenCalledWith(['rust', 'flat-files']);
        });
        expect(onTermSummaryUpdated).toHaveBeenCalledWith(
            expect.objectContaining({ slug: 'flat-files', title: 'Flat Files' }),
        );
    });
});

describe('T4.5 Entries/Index & Taxonomies/Index — DataTable, bulk actions, delete confirm & empty states', () => {
    const baseCollection: CollectionMeta = {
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
        sites: [{ handle: 'default', name: 'Fieldnotes Journal', locale: 'en', code: 'EN' }],
        permissions: { canCreate: true, canEdit: true, canPublish: true, canDelete: true },
    };

    const sampleRows: CollectionEntryRow[] = [
        {
            id: 'e1',
            title: 'Zero-Latency Editorial Systems',
            slug: 'zero-latency',
            uri: '/blog/2026/zero-latency',
            blueprint: 'article',
            blueprintTitle: 'Article',
            status: 'in_review',
            origin: 'mcp',
            originLabel: 'MCP Draft',
            authorName: 'Elena Vance',
            authorInitials: 'EV',
            updatedAt: '2026-12-18T10:00:00Z',
            updatedLabel: 'Today, 10:00',
            updatedRelative: '12m ago',
            sourcePath: 'content/collections/articles/zero-latency.md',
            etag: 'etag-1',
            editUrl: '/cp/collections/articles/entries/e1',
            backlinks: [
                {
                    entryId: 'home-1',
                    title: 'Home Page',
                    collection: 'pages',
                    collectionTitle: 'Pages',
                    field: 'featured',
                    url: '/cp/collections/pages/entries/home-1',
                },
            ],
        },
        {
            id: 'e2',
            title: 'Flat-File Content Stores',
            slug: 'flat-file-stores',
            uri: '/blog/2026/flat-file-stores',
            blueprint: 'article',
            blueprintTitle: 'Article',
            status: 'published',
            origin: 'manual',
            originLabel: 'Manual',
            authorName: 'Theo Brennan',
            authorInitials: 'TB',
            updatedAt: '2026-12-17T10:00:00Z',
            updatedLabel: 'Yesterday, 10:00',
            updatedRelative: '1d ago',
            sourcePath: 'content/collections/articles/flat-file-stores.md',
            etag: 'etag-2',
            editUrl: '/cp/collections/articles/entries/e2',
            backlinks: [],
        },
    ];

    it('renders selection bulk bar, backlink-aware delete confirm dialog, and dispatches bulk actions', () => {
        render(
            <TooltipProvider>
                <EntriesIndex
                    collection={baseCollection}
                    entries={{
                        items: sampleRows,
                        total: 2,
                        page: 1,
                        perPage: 25,
                        totalPages: 1,
                        hasPrev: false,
                        hasNext: false,
                    }}
                    filters={{
                        q: '',
                        status: '',
                        blueprint: '',
                        site: 'default',
                        sort: 'updated',
                        dir: 'desc',
                        page: 1,
                        perPage: 25,
                    }}
                    totalInCollection={2}
                />
            </TooltipProvider>,
        );

        expect(screen.getAllByText('MCP Draft').length).toBeGreaterThan(0);

        // Select both rows via header checkbox
        fireEvent.click(screen.getByRole('checkbox', { name: 'Select all rows' }));
        expect(screen.getByText('2 selected')).toBeInTheDocument();

        // Open delete confirm dialog showing backlink warning & removeLinks option
        fireEvent.click(screen.getByRole('button', { name: /Delete/i }));
        expect(screen.getByText('Delete 2 articles?')).toBeInTheDocument();
        expect(screen.getByText('Home Page')).toBeInTheDocument();

        fireEvent.click(screen.getByRole('button', { name: 'Delete 2 articles' }));
        expect(mockPost).toHaveBeenCalledWith(
            '/cp/collections/articles/bulk',
            expect.objectContaining({
                action: 'delete',
                ids: ['e1', 'e2'],
                force: true,
            }),
            expect.any(Object),
        );
    });

    it('renders empty collection state vs filtered no-results state', () => {
        const { rerender } = render(
            <TooltipProvider>
                <EntriesIndex
                    collection={{ ...baseCollection, title: 'Newsletters', singularTitle: 'Newsletter' }}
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
                        status: '',
                        blueprint: '',
                        site: 'default',
                        sort: 'updated',
                        dir: 'desc',
                        page: 1,
                        perPage: 25,
                    }}
                    totalInCollection={0}
                />
            </TooltipProvider>,
        );

        expect(screen.getByText('No newsletters yet.')).toBeInTheDocument();

        rerender(
            <TooltipProvider>
                <EntriesIndex
                    collection={baseCollection}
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
                        q: 'nonexistent',
                        status: 'published',
                        blueprint: 'all',
                        site: 'default',
                        sort: 'updated',
                        dir: 'desc',
                        page: 1,
                        perPage: 25,
                    }}
                    totalInCollection={12}
                />
            </TooltipProvider>,
        );

        expect(screen.getAllByText(/No articles match/i).length).toBeGreaterThan(0);
        expect(screen.getAllByRole('button', { name: 'Clear filters' }).length).toBeGreaterThan(0);
    });

    it('renders Taxonomies/Index with term counts, Unused chip, and New term dialog', () => {
        const taxonomy: TaxonomyMeta = {
            handle: 'tags',
            title: 'Tags',
            singularTitle: 'Tag',
            route: '/tags/{slug}',
            usedBySummary: 'Used by Articles, Changelog',
            collections: [
                { handle: 'articles', title: 'Articles' },
                { handle: 'changelog', title: 'Changelog' },
            ],
            indexUrl: '/cp/taxonomies/tags',
            createTermUrl: '/cp/api/taxonomies/tags/terms',
            canManage: true,
            canConfigure: true,
            updateUrl: '/cp/taxonomies/tags',
            bulkUrl: '/cp/taxonomies/tags/bulk',
            blueprintUrl: null,
            etag: null,
            linkedCollections: ['articles'],
            deletable: false,
            deleteBlockers: { entryCount: 2, fields: [], globals: [] },
        };
        const terms: TaxonomyTermRow[] = [
            {
                id: 'rust',
                slug: 'rust',
                title: 'Rust',
                uri: '/tags/rust',
                entryCount: 14,
                unused: false,
                usedIn: [{ handle: 'articles', title: 'Articles', count: 14 }],
                updatedAt: '2026-12-18T10:00:00Z',
                updatedLabel: 'Today, 10:00',
                updatedRelative: '12m ago',
                sourcePath: 'content/taxonomies/tags/rust.yaml',
                editUrl: '/cp/taxonomies/tags/terms/rust?site=default',
            },
            {
                id: 'draft-tag',
                slug: 'draft-tag',
                title: 'Draft Tag',
                uri: '/tags/draft-tag',
                entryCount: 0,
                unused: true,
                usedIn: [],
                updatedAt: '2026-12-10T10:00:00Z',
                updatedLabel: 'Dec 10, 10:00',
                updatedRelative: '8d ago',
                sourcePath: 'content/taxonomies/tags/draft-tag.yaml',
                editUrl: '/cp/taxonomies/tags/terms/draft-tag?site=default',
            },
        ];

        render(
            <TooltipProvider>
                <TaxonomiesIndex
                    taxonomy={taxonomy}
                    terms={{
                        items: terms,
                        total: 2,
                        page: 1,
                        perPage: 25,
                        totalPages: 1,
                        hasPrev: false,
                        hasNext: false,
                    }}
                    filters={{
                        q: '',
                        collection: '',
                        usage: 'all',
                        site: 'default',
                        sort: 'entries',
                        dir: 'desc',
                        page: 1,
                        perPage: 25,
                    }}
                    totalInTaxonomy={2}
                    collectionOptions={taxonomy.collections}
                />
            </TooltipProvider>,
        );

        expect(screen.getByText(/Used by Articles, Changelog/)).toBeInTheDocument();
        expect(screen.getAllByText('Unused').length).toBeGreaterThan(0);

        fireEvent.click(screen.getAllByRole('button', { name: /New tag/i })[0]);
        expect(screen.getByRole('heading', { name: 'New Tag' })).toBeInTheDocument();
    });

    it('renders accurate SlugField route previews for literal routes, unrouted collections, and all route tokens', () => {
        const slugField = {
            handle: 'slug',
            display: 'Slug',
            type: 'slug' as const,
            config: { from: 'title' },
        };

        // 1. Literal root route `/` with slug `home` must show `/` (NOT `/home`)
        const rootRender = render(
            <SlugField
                field={slugField}
                name="slug"
                id="slug-root"
                value="home"
                onChange={vi.fn()}
                context={{ site: 'default', routePattern: '/' }}
            />,
        );
        expect(screen.getByTestId('slug-route-preview')).toHaveTextContent(/^\/$/);
        rootRender.unmount();

        // 2. Literal non-root route `/about` without `{slug}` must show `/about` (NOT `/about/company`)
        const literalRender = render(
            <SlugField
                field={slugField}
                name="slug"
                id="slug-literal"
                value="company"
                onChange={vi.fn()}
                context={{ site: 'default', routePattern: '/about' }}
            />,
        );
        expect(screen.getByTestId('slug-route-preview')).toHaveTextContent(/^\/about$/);
        literalRender.unmount();

        // 3. Unrouted collection (`routePattern: null` or `undefined`) must NOT render a fake `/slug` URL
        const unroutedRender = render(
            <SlugField
                field={slugField}
                name="slug"
                id="slug-unrouted"
                value="team-member"
                onChange={vi.fn()}
                context={{ site: 'default', routePattern: null }}
            />,
        );
        expect(screen.queryByTestId('slug-route-preview')).not.toBeInTheDocument();
        expect(screen.queryByText('/team-member')).not.toBeInTheDocument();
        unroutedRender.unmount();

        // 4. Dated route uses `publishedAt` UTC parts (`{year}`, `{month}`, `{day}`), never today's date
        const datedRender = render(
            <SlugField
                field={slugField}
                name="slug"
                id="slug-dated"
                value="field-notes"
                onChange={vi.fn()}
                context={{
                    site: 'default',
                    routePattern: '/articles/{year}/{month}/{day}/{slug}',
                    publishedAt: '2023-07-04T15:30:00Z',
                }}
            />,
        );
        expect(screen.getByTestId('slug-route-preview')).toHaveTextContent(
            /^\/articles\/2023\/07\/04\/field-notes$/,
        );
        datedRender.unmount();

        // 5. Undated entry on a dated route collapses empty date segments (matching Rust `substitute_entry_route`)
        const undatedRender = render(
            <SlugField
                field={slugField}
                name="slug"
                id="slug-undated"
                value="draft-note"
                onChange={vi.fn()}
                context={{
                    site: 'default',
                    routePattern: '/articles/{year}/{month}/{day}/{slug}',
                    publishedAt: null,
                }}
            />,
        );
        expect(screen.getByTestId('slug-route-preview')).toHaveTextContent(
            /^\/articles\/draft-note$/,
        );
        undatedRender.unmount();

        // 6. All metadata & structured tokens (`{site}`, `{collection}`, `{id}`, `{parent_uri}`, suffix)
        const fullTokensRender = render(
            <SlugField
                field={slugField}
                name="slug"
                id="slug-tokens"
                value="routing"
                onChange={vi.fn()}
                context={{
                    site: 'fr',
                    collectionHandle: 'docs',
                    entryId: '01JDOCS0000000000000000001',
                    parentUri: 'guides/basics',
                    routePattern: '/{site}/{collection}/{parent_uri}/{id}/{slug}.html',
                }}
            />,
        );
        expect(screen.getByTestId('slug-route-preview')).toHaveTextContent(
            /^\/fr\/docs\/guides\/basics\/01JDOCS0000000000000000001\/routing\.html$/,
        );
        fullTokensRender.unmount();

        // 7. Create mode keeps `{id}` placeholder when entryId is unset, timezone offsets resolve in UTC,
        //    and empty slug on literal `/` still shows `/` rather than `/your-slug`
        const createIdRender = render(
            <SlugField
                field={slugField}
                name="slug"
                id="slug-create-id"
                value="new-item"
                onChange={vi.fn()}
                context={{
                    site: 'default',
                    collectionHandle: 'items',
                    entryId: null,
                    publishedAt: '2025-12-31T23:30:00-05:00',
                    routePattern: '/{collection}/{year}/{month}/{day}/{id}/{slug}',
                }}
            />,
        );
        expect(screen.getByTestId('slug-route-preview')).toHaveTextContent(
            /^\/items\/2026\/01\/01\/\{id\}\/new-item$/,
        );
        createIdRender.unmount();

        const emptySlugRootRender = render(
            <SlugField
                field={slugField}
                name="slug"
                id="slug-empty-root"
                value=""
                onChange={vi.fn()}
                context={{ site: 'default', routePattern: '/' }}
            />,
        );
        expect(screen.getByTestId('slug-route-preview')).toHaveTextContent(/^\/$/);
        emptySlugRootRender.unmount();

        // 8. Non-entry `data.*` slug fields (e.g. Replicator/block anchor slugs) MUST NOT
        //    inherit the entry's collection `routePattern` unless `field.config.route` is set.
        const blockSlugRender = render(
            <SlugField
                field={{
                    handle: 'anchor',
                    display: 'Anchor',
                    type: 'slug',
                    config: { from: 'heading' },
                }}
                name="data.blocks.0.anchor"
                id="block-anchor-slug"
                value="installation"
                onChange={vi.fn()}
                context={{
                    site: 'default',
                    collectionHandle: 'docs',
                    routePattern: '/docs/{slug}',
                }}
            />,
        );
        expect(screen.queryByTestId('slug-route-preview')).not.toBeInTheDocument();
        expect(screen.queryByText('/docs/installation')).not.toBeInTheDocument();
        blockSlugRender.unmount();

        // 9. Non-entry `data.*` slug field WITH an explicit `field.config.route` previews that route.
        const explicitBlockSlugRender = render(
            <SlugField
                field={{
                    handle: 'anchor',
                    display: 'Anchor',
                    type: 'slug',
                    config: { route: '/guides/{slug}' },
                }}
                name="data.blocks.0.anchor"
                id="block-anchor-explicit"
                value="installation"
                onChange={vi.fn()}
                context={{
                    site: 'default',
                    collectionHandle: 'docs',
                    routePattern: '/docs/{slug}',
                }}
            />,
        );
        expect(screen.getByTestId('slug-route-preview')).toHaveTextContent(
            /^\/guides\/installation$/,
        );
        explicitBlockSlugRender.unmount();
    });
});
