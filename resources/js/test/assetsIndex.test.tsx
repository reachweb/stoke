import * as React from 'react';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { router } from '@inertiajs/react';
import { toast } from 'sonner';
import { TooltipProvider } from '@/components/ui/tooltip';
import AssetsIndexPage from '@/pages/Assets/Index';
import type { SharedPageProps } from '@/types/inertia';
import type {
    AssetFolderNode,
    AssetItemDto,
    AssetPermissions,
    AssetsIndexPayload,
} from '@/types/media';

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
    router: {
        get: vi.fn(),
        visit: vi.fn(),
        reload: vi.fn(),
        on: vi.fn(() => () => {}),
    },
    usePage: () => ({ props: mockPageProps }),
}));

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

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
        collections: [],
        taxonomies: [],
        globals: [],
        navigationsCount: 0,
        assetsCount: 3,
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

function makeAsset(overrides: Partial<AssetItemDto> = {}): AssetItemDto {
    return {
        path: 'images/studio-desk.png',
        filename: 'studio-desk.png',
        folder: 'images',
        disk: 'public',
        url: '/img/custom/images/studio-desk.png',
        thumbUrl: '/img/thumb/images/studio-desk.png',
        previewUrl: '/cp/assets/file/images/studio-desk.png',
        downloadUrl: '/cp/assets/file/images/studio-desk.png?download=1',
        mimeType: 'image/png',
        category: 'image',
        isImage: true,
        isRaster: true,
        isSvg: false,
        size: 348160,
        sizeLabel: '340 KB',
        width: 1920,
        height: 1280,
        dimensions: '1920 × 1280',
        alt: 'Warm studio desk',
        caption: 'Lisbon studio',
        credit: 'Mei Lin Wong',
        missingAlt: false,
        focalPoint: { x: 30, y: 70 },
        focalPointNormalized: [0.3, 0.7],
        updatedAt: '2026-12-18T10:00:00Z',
        updatedLabel: '2 days ago',
        backlinkCount: 2,
        backlinks: [
            {
                id: '01J1',
                kind: 'entry',
                title: 'Hello Assets',
                contextLabel: 'Articles · cover',
                status: 'published',
                url: '/cp/collections/articles/entries/01J1',
            },
            {
                id: 'footer',
                kind: 'global',
                title: 'Footer',
                contextLabel: 'Globals · logo',
                status: null,
                url: null,
            },
        ],
        ...overrides,
    };
}

const deskAsset = makeAsset();

const logoAsset = makeAsset({
    path: 'images/logo.svg',
    filename: 'logo.svg',
    url: '/cp/assets/file/images/logo.svg',
    thumbUrl: null,
    previewUrl: null,
    downloadUrl: '/cp/assets/file/images/logo.svg?download=1',
    mimeType: 'image/svg+xml',
    isRaster: false,
    isSvg: true,
    size: 2048,
    sizeLabel: '2 KB',
    width: null,
    height: null,
    dimensions: null,
    alt: null,
    caption: null,
    credit: null,
    missingAlt: true,
    focalPoint: { x: 50, y: 50 },
    focalPointNormalized: [0.5, 0.5],
    updatedLabel: '1 week ago',
    backlinkCount: 0,
    backlinks: [],
});

const pdfAsset = makeAsset({
    path: 'docs/press-kit.pdf',
    filename: 'press-kit.pdf',
    folder: 'docs',
    url: '/cp/assets/file/docs/press-kit.pdf',
    thumbUrl: null,
    previewUrl: null,
    downloadUrl: '/cp/assets/file/docs/press-kit.pdf?download=1',
    mimeType: 'application/pdf',
    category: 'document',
    isImage: false,
    isRaster: false,
    isSvg: false,
    size: 1048576,
    sizeLabel: '1 MB',
    width: null,
    height: null,
    dimensions: null,
    alt: null,
    caption: null,
    credit: null,
    missingAlt: false,
    updatedLabel: '3 weeks ago',
    backlinkCount: 1,
    backlinks: [
        {
            id: '01J2',
            kind: 'entry',
            title: 'Press',
            contextLabel: 'Pages · download',
            status: 'draft',
            url: '/cp/collections/pages/entries/01J2',
        },
    ],
});

const folderTree: AssetFolderNode[] = [
    {
        path: 'images',
        name: 'images',
        depth: 0,
        directCount: 2,
        totalCount: 5,
        children: [
            {
                path: 'images/2026',
                name: '2026',
                depth: 1,
                directCount: 3,
                totalCount: 3,
                children: [],
            },
        ],
    },
    { path: 'docs', name: 'docs', depth: 0, directCount: 1, totalCount: 1, children: [] },
];

const fullPermissions: AssetPermissions = {
    canUpload: true,
    canEdit: true,
    canDelete: true,
    canCreateFolder: true,
};

interface PayloadOverrides {
    assets?: AssetItemDto[];
    folders?: AssetFolderNode[];
    filters?: Partial<AssetsIndexPayload['filters']>;
    summary?: Partial<AssetsIndexPayload['summary']>;
    permissions?: Partial<AssetPermissions>;
    limits?: Partial<AssetsIndexPayload['limits']>;
    brand?: Partial<SharedPageProps['brand']>;
}

function buildProps(overrides: PayloadOverrides = {}): Record<string, unknown> {
    const assets = overrides.assets ?? [deskAsset, logoAsset, pdfAsset];
    return {
        ...sharedBase,
        brand: { ...sharedBase.brand, ...overrides.brand },
        assets,
        folders: overrides.folders ?? folderTree,
        filters: {
            folder: '',
            q: '',
            mime: 'all',
            sort: 'newest',
            select: null,
            ...overrides.filters,
        },
        summary: {
            totalFiles: 9,
            folderFiles: assets.length,
            totalBytes: 4_000_000,
            totalSizeLabel: '3.8 MB',
            folderBytes: 1_400_000,
            folderSizeLabel: '1.3 MB',
            missingAltCount: 1,
            diskRootLabel: 'public/assets',
            ...overrides.summary,
        },
        permissions: { ...fullPermissions, ...overrides.permissions },
        limits: {
            maxUploadBytes: 25 * 1024 * 1024,
            maxUploadLabel: '25 MB',
            maxWidth: 8192,
            maxHeight: 8192,
            maxMegapixels: 25,
            allowedMimeTypes: ['image/png', 'image/jpeg', 'image/svg+xml', 'application/pdf'],
            ...overrides.limits,
        },
    };
}

function Page() {
    return (
        <TooltipProvider>
            <AssetsIndexPage />
        </TooltipProvider>
    );
}

function renderPage(overrides: PayloadOverrides = {}) {
    mockPageProps = buildProps(overrides);
    const utils = render(<Page />);
    return {
        ...utils,
        rerenderWith(next: PayloadOverrides) {
            mockPageProps = buildProps(next);
            utils.rerender(<Page />);
        },
    };
}

function tile(path: string): HTMLElement {
    const el = document.querySelector<HTMLElement>(`[data-asset-tile="${path}"]`);
    if (!el) throw new Error(`No grid tile for ${path}`);
    return el;
}

function queryTile(path: string): HTMLElement | null {
    return document.querySelector<HTMLElement>(`[data-asset-tile="${path}"]`);
}

function row(path: string): HTMLElement {
    const el = document.querySelector<HTMLElement>(`[data-asset-row="${path}"]`);
    if (!el) throw new Error(`No list row for ${path}`);
    return el;
}

function inspector(): HTMLElement {
    const el = screen.getByText('Details').closest('aside');
    if (!el) throw new Error('Inspector not rendered');
    return el as HTMLElement;
}

function folderRail(): HTMLElement {
    const el = screen.getByText('Folders').closest('aside');
    if (!el) throw new Error('Folder rail not rendered');
    return el as HTMLElement;
}

function stageHeader(): HTMLElement {
    return screen.getByTestId('assets-drop-stage');
}

function jsonResponse(body: unknown, status = 200): Response {
    return new Response(JSON.stringify(body), {
        status,
        headers: { 'Content-Type': 'application/json' },
    });
}

function makeFile(name: string, type = 'image/png', size = 2048): File {
    const file = new File(['x'.repeat(8)], name, { type });
    Object.defineProperty(file, 'size', { value: size });
    return file;
}

// ---------------------------------------------------------------------------
// XMLHttpRequest fake (uploads with onProgress go through XHR in assetApi)
// ---------------------------------------------------------------------------

class FakeXHR {
    static instances: FakeXHR[] = [];

    upload: { onprogress: ((ev: Partial<ProgressEvent>) => void) | null } = { onprogress: null };
    onload: (() => void) | null = null;
    onerror: (() => void) | null = null;
    onabort: (() => void) | null = null;
    ontimeout: (() => void) | null = null;
    status = 0;
    responseText = '';
    withCredentials = false;
    method = '';
    url = '';
    body: FormData | null = null;
    requestHeaders: Record<string, string> = {};
    responseHeaders: Record<string, string> = {};

    open(method: string, url: string) {
        this.method = method;
        this.url = url;
    }

    setRequestHeader(name: string, value: string) {
        this.requestHeaders[name] = value;
    }

    getResponseHeader(name: string): string | null {
        return this.responseHeaders[name.toLowerCase()] ?? null;
    }

    send(body: FormData) {
        this.body = body;
        FakeXHR.instances.push(this);
    }

    progress(loaded: number, total: number) {
        this.upload.onprogress?.({ lengthComputable: true, loaded, total });
    }

    respond(status: number, body: unknown) {
        this.status = status;
        this.responseText = JSON.stringify(body);
        this.onload?.();
    }

    fail() {
        this.onerror?.();
    }
}

async function nextXhr(index: number): Promise<FakeXHR> {
    await waitFor(() => expect(FakeXHR.instances.length).toBeGreaterThan(index));
    return FakeXHR.instances[index];
}

const originalFetch = globalThis.fetch;

beforeEach(() => {
    vi.clearAllMocks();
    FakeXHR.instances = [];
    vi.stubGlobal('XMLHttpRequest', FakeXHR);
});

afterEach(() => {
    vi.unstubAllGlobals();
    globalThis.fetch = originalFetch;
});

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

describe('Assets index: rendering', () => {
    it('renders folder tree, summary, and grid tiles with badges, and selects the first asset', () => {
        renderPage();

        const rail = folderRail();
        // Nested folder tree with counts
        const imagesBtn = within(rail).getByRole('button', { name: /images\s*5/ });
        expect(imagesBtn).toBeInTheDocument();
        expect(within(rail).getByRole('button', { name: /2026\s*3/ })).toBeInTheDocument();
        expect(within(rail).getByRole('button', { name: /docs\s*1/ })).toBeInTheDocument();
        expect(within(rail).getByRole('button', { name: /All assets\s*9/ })).toBeInTheDocument();
        expect(within(rail).getByText('9 files')).toBeInTheDocument();
        expect(within(rail).getByText('3.8 MB')).toBeInTheDocument();
        expect(within(rail).getByText(/Max 25 MB · 25 MP/)).toBeInTheDocument();

        // Stage heading + folder summary
        expect(screen.getByRole('heading', { level: 1, name: 'Assets' })).toBeInTheDocument();
        expect(within(stageHeader()).getByText(/3 files ·/)).toBeInTheDocument();

        // Tiles
        const desk = tile(deskAsset.path);
        expect(within(desk).getByRole('img')).toHaveAttribute('src', deskAsset.thumbUrl);
        expect(within(desk).getByRole('img')).toHaveAttribute('alt', 'Warm studio desk');
        expect(within(desk).getByRole('img')).toHaveStyle({ objectPosition: '30% 70%' });
        expect(within(desk).getByText('1920 × 1280 · 340 KB')).toBeInTheDocument();
        expect(within(desk).getByText('2')).toBeInTheDocument(); // backlink count
        expect(within(desk).queryByText('No alt text')).not.toBeInTheDocument();

        const logo = tile(logoAsset.path);
        expect(within(logo).getByText('No alt text')).toBeInTheDocument();
        expect(within(logo).getByText('SVG')).toBeInTheDocument();
        // Falls back to url when no thumb, filename as alt when no alt text
        expect(within(logo).getByRole('img')).toHaveAttribute('src', logoAsset.url);
        expect(within(logo).getByRole('img')).toHaveAttribute('alt', 'logo.svg');

        const pdf = tile(pdfAsset.path);
        expect(within(pdf).queryByRole('img')).not.toBeInTheDocument();
        expect(within(pdf).getByText('PDF')).toBeInTheDocument();

        // First asset selected by default
        expect(desk).toHaveAttribute('aria-pressed', 'true');
        expect(logo).toHaveAttribute('aria-pressed', 'false');
        expect(within(inspector()).getByText('studio-desk.png')).toBeInTheDocument();
    });

    it('shows "No subfolders yet" and falls back to category for extension-less documents', () => {
        renderPage({
            folders: [],
            assets: [makeAsset({ ...pdfAsset, path: 'docs/README', filename: 'README' })],
        });
        expect(within(folderRail()).getByText('No subfolders yet')).toBeInTheDocument();
        expect(within(tile('docs/README')).getByText('DOCUMENT')).toBeInTheDocument();
    });

    it('preselects the asset named by filters.select', () => {
        renderPage({ filters: { select: pdfAsset.path } });
        expect(tile(pdfAsset.path)).toHaveAttribute('aria-pressed', 'true');
        expect(tile(deskAsset.path)).toHaveAttribute('aria-pressed', 'false');
        const insp = inspector();
        expect(within(insp).getByText('PDF document')).toBeInTheDocument();
        // Documents have no focal point or crop entry points
        expect(within(insp).getByText('PDF')).toBeInTheDocument();
        expect(within(insp).queryByRole('button', { name: 'Focal point' })).not.toBeInTheDocument();
        expect(within(insp).queryByRole('button', { name: 'Crop' })).not.toBeInTheDocument();
    });

    it('shows the inspector placeholder when there is nothing selected', () => {
        renderPage({ assets: [] });
        expect(
            screen.getByText('Select an asset to inspect metadata, focal point, and usage.'),
        ).toBeInTheDocument();
    });

    it('omits the SVG filter pill when SVG uploads are not allowed', () => {
        const { unmount } = renderPage();
        expect(screen.getByRole('button', { name: 'SVG' })).toBeInTheDocument();
        unmount();
        renderPage({ limits: { allowedMimeTypes: ['image/png'] } });
        expect(screen.queryByRole('button', { name: 'SVG' })).not.toBeInTheDocument();
    });
});

describe('Assets index: selection and inspector', () => {
    it('switches the single selection and inspector contents when a tile is clicked', () => {
        renderPage();
        fireEvent.click(tile(logoAsset.path));

        expect(tile(logoAsset.path)).toHaveAttribute('aria-pressed', 'true');
        expect(tile(deskAsset.path)).toHaveAttribute('aria-pressed', 'false');
        expect(document.querySelectorAll('[data-asset-tile][aria-pressed="true"]')).toHaveLength(1);

        const insp = inspector();
        expect(within(insp).getByText('logo.svg')).toBeInTheDocument();
        expect(within(insp).getByText('SVG image')).toBeInTheDocument();
        expect(within(insp).getByLabelText('Alt text')).toHaveValue('');
        expect(within(insp).getByText('Recommended for accessibility & SEO')).toBeInTheDocument();
        expect(
            within(insp).getByText('Not referenced by any entries, globals, or navigations.'),
        ).toBeInTheDocument();
        // Preview falls back to url when there is no preview/thumb URL
        expect(within(insp).getByRole('img')).toHaveAttribute('src', logoAsset.url);
    });

    it('shows technical specs, focal point, metadata and backlinks for the selected image', () => {
        renderPage();
        const insp = inspector();

        expect(within(insp).getByRole('img')).toHaveAttribute('src', deskAsset.previewUrl);
        expect(within(insp).getByText(/1920 × 1280/)).toBeInTheDocument();
        expect(within(insp).getByText(/340 KB/)).toBeInTheDocument();
        expect(within(insp).getByText('PNG image')).toBeInTheDocument();
        expect(within(insp).getByText('30% · 70%')).toBeInTheDocument();
        expect(within(insp).getByRole('button', { name: 'Focal point' })).toBeInTheDocument();
        expect(within(insp).getByRole('button', { name: 'Crop' })).toBeInTheDocument();
        expect(within(insp).getByLabelText('Alt text')).toHaveValue('Warm studio desk');
        expect(within(insp).getByLabelText('Caption')).toHaveValue('Lisbon studio');
        expect(within(insp).getByLabelText('Credit')).toHaveValue('Mei Lin Wong');
        expect(within(insp).queryByText('Recommended for accessibility & SEO')).toBeNull();

        // Linked backlink renders as a link, unlinked backlink as plain text
        const linked = within(insp).getByRole('link', { name: /Hello Assets/ });
        expect(linked).toHaveAttribute('href', '/cp/collections/articles/entries/01J1');
        expect(within(insp).getByText('Footer').closest('a')).toBeNull();
        expect(within(insp).getByText('Globals · logo')).toBeInTheDocument();

        expect(within(insp).getByRole('link', { name: /Download/ })).toHaveAttribute(
            'href',
            deskAsset.downloadUrl,
        );
    });

    it('copies the asset path to the clipboard and reports clipboard failures', async () => {
        const writeText = vi.fn().mockResolvedValueOnce(undefined).mockRejectedValueOnce(new Error('denied'));
        vi.stubGlobal('navigator', { ...navigator, clipboard: { writeText } });
        renderPage();

        fireEvent.click(screen.getByRole('button', { name: 'Copy asset path' }));
        await waitFor(() => expect(toast.success).toHaveBeenCalledWith('Copied asset path.'));
        expect(writeText).toHaveBeenCalledWith('images/studio-desk.png');

        fireEvent.click(screen.getByRole('button', { name: 'Copy asset path' }));
        await waitFor(() =>
            expect(toast.error).toHaveBeenCalledWith('Unable to copy path to clipboard.'),
        );
    });

    it('keeps the selection when Inertia props refresh, and falls back when the asset disappears', () => {
        const { rerenderWith } = renderPage();
        fireEvent.click(tile(logoAsset.path));

        // Reload with the same asset still present but with updated alt text
        const updatedLogo = { ...logoAsset, alt: 'Fieldnotes wordmark', missingAlt: false };
        rerenderWith({ assets: [deskAsset, updatedLogo, pdfAsset] });
        expect(tile(logoAsset.path)).toHaveAttribute('aria-pressed', 'true');
        expect(within(inspector()).getByLabelText('Alt text')).toHaveValue('Fieldnotes wordmark');
        expect(within(tile(logoAsset.path)).queryByText('No alt text')).not.toBeInTheDocument();

        // Reload without the selected asset → first asset becomes selected
        rerenderWith({ assets: [pdfAsset, deskAsset] });
        expect(queryTile(logoAsset.path)).toBeNull();
        expect(tile(pdfAsset.path)).toHaveAttribute('aria-pressed', 'true');

        // Server-driven select wins
        rerenderWith({ assets: [pdfAsset, deskAsset], filters: { select: deskAsset.path } });
        expect(tile(deskAsset.path)).toHaveAttribute('aria-pressed', 'true');
    });
});

describe('Assets index: list view', () => {
    it('renders the table with alt status, usage and dates, and selects rows on click', () => {
        renderPage();
        fireEvent.click(screen.getByRole('button', { name: 'List view' }));

        expect(screen.getByRole('button', { name: 'List view' })).toHaveAttribute('aria-pressed', 'true');
        expect(screen.getByRole('button', { name: 'Grid view' })).toHaveAttribute('aria-pressed', 'false');
        expect(queryTile(deskAsset.path)).toBeNull();

        const deskRow = row(deskAsset.path);
        expect(within(deskRow).getByText('Warm studio desk')).toBeInTheDocument();
        expect(within(deskRow).getByText('2 items')).toBeInTheDocument();
        expect(within(deskRow).getByText('2 days ago')).toBeInTheDocument();

        const logoRow = row(logoAsset.path);
        expect(within(logoRow).getByText('Missing')).toBeInTheDocument();
        expect(within(logoRow).getByText('Unused')).toBeInTheDocument();

        const pdfRow = row(pdfAsset.path);
        expect(within(pdfRow).getByText('1 item')).toBeInTheDocument();
        expect(within(pdfRow).queryByRole('img')).toBeNull();
        expect(within(pdfRow).getAllByText('—').length).toBeGreaterThanOrEqual(2);

        fireEvent.click(pdfRow);
        expect(within(inspector()).getByText('PDF document')).toBeInTheDocument();

        fireEvent.click(screen.getByRole('button', { name: 'Grid view' }));
        expect(tile(pdfAsset.path)).toHaveAttribute('aria-pressed', 'true');
    });
});

describe('Assets index: empty states', () => {
    it('shows the empty-folder state with an upload CTA that opens the file picker', () => {
        renderPage({ assets: [] });
        expect(screen.getByText('This folder is empty')).toBeInTheDocument();
        expect(screen.queryByRole('button', { name: 'Clear filters' })).toBeNull();

        const input = screen.getByLabelText('Upload assets') as HTMLInputElement;
        const clickSpy = vi.spyOn(input, 'click');
        fireEvent.click(screen.getByRole('button', { name: 'Upload files' }));
        expect(clickSpy).toHaveBeenCalled();
    });

    it('shows "No matching assets" when a filter is active and clears filters without re-applying the old type filter', async () => {
        renderPage({ assets: [], filters: { q: 'desk', mime: 'images', folder: 'images' } });
        expect(screen.getByText('No matching assets')).toBeInTheDocument();

        fireEvent.click(screen.getByRole('button', { name: 'Clear filters' }));
        expect(router.get).toHaveBeenCalledTimes(1);
        expect(router.get).toHaveBeenCalledWith(
            '/cp/assets',
            { folder: 'images' },
            { preserveState: true, preserveScroll: true, replace: true },
        );
        expect(screen.getByLabelText('Search assets')).toHaveValue('');

        // Waiting past the 220ms search debounce must NOT fire a second visit restoring `mime: 'images'`.
        await act(async () => {
            await new Promise((r) => setTimeout(r, 300));
        });
        expect(router.get).toHaveBeenCalledTimes(1);
    });

    it('hides the upload CTA without upload permission', () => {
        renderPage({ assets: [], permissions: { canUpload: false } });
        expect(screen.queryByRole('button', { name: 'Upload files' })).toBeNull();
    });
});

describe('Assets index: search, filters and sort', () => {
    it('debounces search input and navigates with the trimmed query, preserving other filters', async () => {
        renderPage({ filters: { folder: 'images', mime: 'images', sort: 'name' } });
        const search = screen.getByLabelText('Search assets');

        fireEvent.change(search, { target: { value: '  desk ' } });
        expect(router.get).not.toHaveBeenCalled();

        await waitFor(() =>
            expect(router.get).toHaveBeenCalledWith(
                '/cp/assets',
                { folder: 'images', q: 'desk', mime: 'images', sort: 'name' },
                expect.objectContaining({ preserveState: true, replace: true }),
            ),
        );
        expect(router.get).toHaveBeenCalledTimes(1);
    });

    it('coalesces rapid keystrokes into a single navigation', async () => {
        renderPage();
        const search = screen.getByLabelText('Search assets');
        fireEvent.change(search, { target: { value: 'd' } });
        fireEvent.change(search, { target: { value: 'de' } });
        fireEvent.change(search, { target: { value: 'desk' } });

        await waitFor(() => expect(router.get).toHaveBeenCalledTimes(1));
        expect(router.get).toHaveBeenCalledWith('/cp/assets', { q: 'desk' }, expect.anything());
    });

    it('cancels the pending search debounce when clicking a folder immediately after typing', async () => {
        renderPage();
        const search = screen.getByLabelText('Search assets');

        fireEvent.change(search, { target: { value: 'desk' } });
        fireEvent.click(within(folderRail()).getByRole('button', { name: /images\s*5/ }));

        // Immediately navigates to the clicked folder with the typed query in a single visit.
        expect(router.get).toHaveBeenCalledTimes(1);
        expect(router.get).toHaveBeenCalledWith(
            '/cp/assets',
            { folder: 'images', q: 'desk' },
            expect.anything(),
        );

        // Waiting past the 220ms debounce must NOT revert the folder back to root.
        await act(async () => {
            await new Promise((r) => setTimeout(r, 300));
        });
        expect(router.get).toHaveBeenCalledTimes(1);
    });

    it('navigates when mime pills, missing-alt toggle and sort change', () => {
        renderPage({ filters: { mime: 'images' } });

        expect(screen.getByRole('button', { name: 'Images' })).toHaveAttribute('aria-pressed', 'true');
        expect(screen.getByRole('button', { name: 'All' })).toHaveAttribute('aria-pressed', 'false');

        fireEvent.click(screen.getByRole('button', { name: 'Documents' }));
        expect(router.get).toHaveBeenLastCalledWith('/cp/assets', { mime: 'documents' }, expect.anything());

        fireEvent.click(screen.getByRole('button', { name: 'All' }));
        expect(router.get).toHaveBeenLastCalledWith('/cp/assets', {}, expect.anything());

        const missingAlt = screen.getByRole('button', { name: /Missing alt text/ });
        expect(missingAlt).toHaveAttribute('aria-pressed', 'false');
        expect(within(missingAlt).getByText('1')).toBeInTheDocument();
        fireEvent.click(missingAlt);
        expect(router.get).toHaveBeenLastCalledWith('/cp/assets', { mime: 'missing_alt' }, expect.anything());

        fireEvent.change(screen.getByLabelText('Sort assets'), { target: { value: 'size' } });
        expect(router.get).toHaveBeenLastCalledWith(
            '/cp/assets',
            { mime: 'images', sort: 'size' },
            expect.anything(),
        );

        // "newest" is the default and is dropped from the query string
        fireEvent.change(screen.getByLabelText('Sort assets'), { target: { value: 'oldest' } });
        expect(router.get).toHaveBeenLastCalledWith(
            '/cp/assets',
            { mime: 'images', sort: 'oldest' },
            expect.anything(),
        );
    });

    it('toggles the missing-alt filter off when it is already active', () => {
        renderPage({ filters: { mime: 'missing_alt', sort: 'name' } });
        const missingAlt = screen.getByRole('button', { name: /Missing alt text/ });
        expect(missingAlt).toHaveAttribute('aria-pressed', 'true');
        fireEvent.click(missingAlt);
        expect(router.get).toHaveBeenLastCalledWith('/cp/assets', { sort: 'name' }, expect.anything());
    });

    it('respects a custom CP prefix (trailing slash stripped)', () => {
        renderPage({ brand: { cpPrefix: '/admin/' } });
        fireEvent.click(screen.getByRole('button', { name: 'Documents' }));
        expect(router.get).toHaveBeenCalledWith('/admin/assets', { mime: 'documents' }, expect.anything());
    });
});

describe('Assets index: folder navigation and breadcrumbs', () => {
    it('navigates into folders from the rail and back to all assets', () => {
        renderPage();
        const rail = folderRail();

        fireEvent.click(within(rail).getByRole('button', { name: /2026/ }));
        expect(router.get).toHaveBeenLastCalledWith('/cp/assets', { folder: 'images/2026' }, expect.anything());

        fireEvent.click(within(rail).getByRole('button', { name: /All assets/ }));
        expect(router.get).toHaveBeenLastCalledWith('/cp/assets', {}, expect.anything());
    });

    it('renders breadcrumbs for a nested folder and navigates via each crumb', () => {
        renderPage({ filters: { folder: 'images/2026', q: 'desk' } });

        expect(screen.getByRole('heading', { level: 1, name: '2026' })).toBeInTheDocument();

        // Top bar breadcrumbs link to parent folders; the current folder is plain text
        const topNav = screen.getByRole('navigation', { name: 'Breadcrumb' });
        expect(within(topNav).getByRole('link', { name: 'Assets' })).toHaveAttribute('href', '/cp/assets');
        expect(within(topNav).getByRole('link', { name: 'images' })).toHaveAttribute(
            'href',
            '/cp/assets?folder=images',
        );
        expect(within(topNav).queryByRole('link', { name: '2026' })).toBeNull();

        // Stage breadcrumbs navigate while preserving the active query
        const stage = stageHeader();
        fireEvent.click(within(stage).getByRole('button', { name: 'images' }));
        expect(router.get).toHaveBeenLastCalledWith(
            '/cp/assets',
            { folder: 'images', q: 'desk' },
            expect.anything(),
        );
        fireEvent.click(within(stage).getByRole('button', { name: 'All assets' }));
        expect(router.get).toHaveBeenLastCalledWith('/cp/assets', { q: 'desk' }, expect.anything());
    });
});

describe('Assets index: uploads', () => {
    it('uploads a picked file into the active folder with live progress, then selects it', async () => {
        renderPage({ filters: { folder: 'images' } });
        const uploaded = makeAsset({
            path: 'images/new-cover.png',
            filename: 'new-cover.png',
            alt: null,
            missingAlt: true,
            backlinkCount: 0,
            backlinks: [],
        });

        fireEvent.change(screen.getByLabelText('Upload assets'), {
            target: { files: [makeFile('new-cover.png', 'image/png', 4096)] },
        });

        const xhr = await nextXhr(0);
        expect(xhr.method).toBe('POST');
        expect(xhr.url).toBe('/cp/assets/upload');
        expect(xhr.body?.get('folder')).toBe('images');
        expect(xhr.body?.get('replace_path')).toBeNull();
        expect((xhr.body?.get('file') as File).name).toBe('new-cover.png');

        const queue = screen.getByTestId('upload-progress-queue');
        expect(within(queue).getByText('Uploading 1 of 1 file')).toBeInTheDocument();
        expect(within(queue).getByText('new-cover.png')).toBeInTheDocument();
        expect(within(queue).queryByRole('button', { name: 'Dismiss upload queue' })).toBeNull();

        act(() => xhr.progress(2048, 4096));
        expect(within(queue).getByText('50%')).toBeInTheDocument();

        act(() => xhr.respond(201, { ok: true, asset: uploaded, path: uploaded.path, url: uploaded.url }));

        await waitFor(() => expect(toast.success).toHaveBeenCalledWith('Uploaded "new-cover.png".'));
        expect(within(queue).getByText('1 of 1 uploaded')).toBeInTheDocument();
        expect(within(queue).getByText('4 KB')).toBeInTheDocument();
        expect(router.reload).toHaveBeenCalledWith({ only: ['assets', 'folders', 'summary'] });

        // New asset is prepended and selected
        expect(tile(uploaded.path)).toHaveAttribute('aria-pressed', 'true');
        expect(document.querySelector('[data-asset-tile]')).toBe(tile(uploaded.path));

        // Hide / show / dismiss queue
        fireEvent.click(within(queue).getByRole('button', { name: 'Hide' }));
        expect(within(queue).queryByText('new-cover.png')).toBeNull();
        fireEvent.click(within(queue).getByRole('button', { name: 'Show' }));
        expect(within(queue).getByText('new-cover.png')).toBeInTheDocument();
        fireEvent.click(within(queue).getByRole('button', { name: 'Dismiss upload queue' }));
        expect(screen.queryByTestId('upload-progress-queue')).toBeNull();
    });

    it('uploads several files sequentially and reports server validation errors per file', async () => {
        renderPage();
        const a = makeAsset({ path: 'a.png', filename: 'a.png', folder: '', backlinks: [], backlinkCount: 0 });
        const c = makeAsset({ path: 'c.png', filename: 'c.png', folder: '', backlinks: [], backlinkCount: 0 });

        fireEvent.change(screen.getByLabelText('Upload assets'), {
            target: {
                files: [makeFile('a.png'), makeFile('b.exe', 'application/x-msdownload'), makeFile('c.png')],
            },
        });

        const first = await nextXhr(0);
        // Root folder → no folder field sent
        expect(first.body?.get('folder')).toBeNull();
        const queue = screen.getByTestId('upload-progress-queue');
        expect(within(queue).getByText('Uploading 3 of 3 files')).toBeInTheDocument();
        // Only one request in flight at a time
        expect(FakeXHR.instances).toHaveLength(1);
        act(() => first.respond(200, { ok: true, asset: a }));

        const second = await nextXhr(1);
        expect((second.body?.get('file') as File).name).toBe('b.exe');
        act(() => second.respond(422, { message: 'File type is not allowed.' }));

        const third = await nextXhr(2);
        act(() => third.respond(200, { ok: true, asset: c }));

        await waitFor(() => expect(toast.success).toHaveBeenCalledWith('Uploaded 2 assets.'));
        expect(toast.error).toHaveBeenCalledWith('b.exe: File type is not allowed.');
        expect(within(queue).getByText('2 of 3 uploaded')).toBeInTheDocument();
        expect(within(queue).getByText('Failed')).toBeInTheDocument();
        expect(within(queue).getByText('File type is not allowed.')).toBeInTheDocument();

        expect(tile('a.png')).toBeInTheDocument();
        expect(tile('c.png')).toHaveAttribute('aria-pressed', 'true');
        expect(router.reload).toHaveBeenCalledTimes(1);
    });

    it('shows an error toast and does not reload when every upload fails', async () => {
        renderPage();
        fireEvent.change(screen.getByLabelText('Upload assets'), {
            target: { files: [makeFile('huge.png')] },
        });
        const xhr = await nextXhr(0);
        act(() => xhr.fail());

        await waitFor(() =>
            expect(toast.error).toHaveBeenCalledWith(
                'huge.png: Network error while uploading huge.png.',
            ),
        );
        const queue = screen.getByTestId('upload-progress-queue');
        expect(within(queue).getByText('0 of 1 uploaded')).toBeInTheDocument();
        expect(toast.success).not.toHaveBeenCalled();
        expect(router.reload).not.toHaveBeenCalled();
    });

    it('falls back to a generic status message when the server error has no body message', async () => {
        renderPage();
        fireEvent.change(screen.getByLabelText('Upload assets'), {
            target: { files: [makeFile('x.png')] },
        });
        const xhr = await nextXhr(0);
        act(() => xhr.respond(500, {}));
        await waitFor(() => expect(toast.error).toHaveBeenCalledWith('x.png: Upload failed (500).'));
    });

    it('replaces the selected asset in place', async () => {
        renderPage();
        const replaced = { ...deskAsset, size: 999, sizeLabel: '999 B', dimensions: '800 × 600' };

        const input = screen.getByLabelText('Replace selected asset') as HTMLInputElement;
        const clickSpy = vi.spyOn(input, 'click');
        fireEvent.click(within(inspector()).getByRole('button', { name: /Replace/ }));
        expect(clickSpy).toHaveBeenCalled();

        fireEvent.change(input, { target: { files: [makeFile('studio-desk-v2.png')] } });
        const xhr = await nextXhr(0);
        expect(xhr.body?.get('replace_path')).toBe(deskAsset.path);
        expect(xhr.body?.get('folder')).toBeNull();

        act(() => xhr.respond(200, { ok: true, asset: replaced }));
        await waitFor(() => expect(toast.success).toHaveBeenCalledWith('Replaced "studio-desk.png".'));
        expect(within(tile(deskAsset.path)).getByText('800 × 600 · 999 B')).toBeInTheDocument();
        expect(document.querySelectorAll(`[data-asset-tile="${deskAsset.path}"]`)).toHaveLength(1);
    });

    it('ignores an empty file selection', async () => {
        renderPage();
        fireEvent.change(screen.getByLabelText('Upload assets'), { target: { files: [] } });
        fireEvent.change(screen.getByLabelText('Replace selected asset'), { target: { files: [] } });
        await new Promise((r) => setTimeout(r, 10));
        expect(FakeXHR.instances).toHaveLength(0);
        expect(screen.queryByTestId('upload-progress-queue')).toBeNull();
    });

    it('shows a drop overlay while dragging files and uploads dropped files', async () => {
        renderPage({ filters: { folder: 'images/2026' } });
        const stage = screen.getByTestId('assets-drop-stage');

        // Non-file drags are ignored
        fireEvent.dragEnter(stage, { dataTransfer: { types: ['text/plain'], files: [] } });
        expect(screen.queryByTestId('assets-drop-overlay')).toBeNull();

        fireEvent.dragEnter(stage, { dataTransfer: { types: ['Files'], files: [] } });
        fireEvent.dragEnter(stage, { dataTransfer: { types: ['Files'], files: [] } });
        fireEvent.dragOver(stage, { dataTransfer: { types: ['Files'], files: [] } });
        const overlay = screen.getByTestId('assets-drop-overlay');
        expect(within(overlay).getByText('Drop files to upload')).toBeInTheDocument();
        expect(within(overlay).getByText('images/2026')).toBeInTheDocument();

        // Nested dragleave keeps the overlay until depth returns to zero
        fireEvent.dragLeave(stage);
        expect(screen.getByTestId('assets-drop-overlay')).toBeInTheDocument();
        fireEvent.dragLeave(stage);
        expect(screen.queryByTestId('assets-drop-overlay')).toBeNull();

        fireEvent.dragEnter(stage, { dataTransfer: { types: ['Files'], files: [] } });
        fireEvent.drop(stage, { dataTransfer: { types: ['Files'], files: [makeFile('dropped.png')] } });
        expect(screen.queryByTestId('assets-drop-overlay')).toBeNull();

        const xhr = await nextXhr(0);
        expect(xhr.body?.get('folder')).toBe('images/2026');
        expect((xhr.body?.get('file') as File).name).toBe('dropped.png');
    });

    it('shows the root destination in the drop overlay and ignores drops with no files', async () => {
        renderPage();
        const stage = screen.getByTestId('assets-drop-stage');
        fireEvent.dragEnter(stage, { dataTransfer: { types: ['Files'], files: [] } });
        expect(within(screen.getByTestId('assets-drop-overlay')).getByText('public/assets')).toBeInTheDocument();
        fireEvent.drop(stage, { dataTransfer: { types: ['Files'], files: [] } });
        await new Promise((r) => setTimeout(r, 10));
        expect(FakeXHR.instances).toHaveLength(0);
    });

    it('ignores drag-and-drop entirely without upload permission', async () => {
        renderPage({ permissions: { canUpload: false } });
        const stage = screen.getByTestId('assets-drop-stage');
        fireEvent.dragEnter(stage, { dataTransfer: { types: ['Files'], files: [] } });
        fireEvent.dragOver(stage, { dataTransfer: { types: ['Files'], files: [] } });
        expect(screen.queryByTestId('assets-drop-overlay')).toBeNull();
        fireEvent.drop(stage, { dataTransfer: { types: ['Files'], files: [makeFile('nope.png')] } });

        // Even the hidden input refuses to upload
        fireEvent.change(screen.getByLabelText('Upload assets'), {
            target: { files: [makeFile('nope.png')] },
        });
        await new Promise((r) => setTimeout(r, 10));
        expect(FakeXHR.instances).toHaveLength(0);
        expect(screen.queryByTestId('upload-progress-queue')).toBeNull();
    });

    it('opens the file picker from the top bar Upload button', () => {
        renderPage();
        const input = screen.getByLabelText('Upload assets') as HTMLInputElement;
        const clickSpy = vi.spyOn(input, 'click');
        fireEvent.click(screen.getByRole('button', { name: 'Upload' }));
        expect(clickSpy).toHaveBeenCalled();
    });
});

describe('Assets index: inline metadata editing', () => {
    it('only offers Save once a field changes, then PUTs metadata and refreshes', async () => {
        const saved = {
            ...deskAsset,
            alt: 'Desk with notebook',
            caption: 'Lisbon studio, 2026',
            credit: 'Photo: Mei Lin Wong',
        };
        const fetchMock = vi.fn().mockResolvedValue(jsonResponse({ ok: true, asset: saved, message: 'Metadata saved.' }));
        globalThis.fetch = fetchMock as unknown as typeof fetch;

        renderPage();
        const insp = inspector();
        expect(within(insp).queryByRole('button', { name: 'Save metadata' })).toBeNull();

        fireEvent.change(within(insp).getByLabelText('Alt text'), { target: { value: 'Desk with notebook' } });
        fireEvent.change(within(insp).getByLabelText('Caption'), { target: { value: 'Lisbon studio, 2026' } });
        fireEvent.change(within(insp).getByLabelText('Credit'), { target: { value: 'Photo: Mei Lin Wong' } });

        await act(async () => {
            fireEvent.click(within(insp).getByRole('button', { name: 'Save metadata' }));
        });

        await waitFor(() => expect(toast.success).toHaveBeenCalledWith('Metadata saved.'));
        expect(fetchMock).toHaveBeenCalledTimes(1);
        const [url, init] = fetchMock.mock.calls[0] as [string, RequestInit];
        expect(url).toBe('/cp/assets/meta');
        expect(init.method).toBe('PUT');
        expect(JSON.parse(init.body as string)).toEqual({
            path: deskAsset.path,
            alt: 'Desk with notebook',
            caption: 'Lisbon studio, 2026',
            credit: 'Photo: Mei Lin Wong',
        });
        expect(router.reload).toHaveBeenCalledWith({ only: ['assets', 'summary'] });
        // Saved values become the new baseline → Save button disappears
        await waitFor(() =>
            expect(within(insp).queryByRole('button', { name: 'Save metadata' })).toBeNull(),
        );
        expect(within(tile(deskAsset.path)).getByRole('img')).toHaveAttribute('alt', 'Desk with notebook');
    });

    it('reports metadata save failures with the server message and keeps edits', async () => {
        globalThis.fetch = vi
            .fn()
            .mockResolvedValue(jsonResponse({ message: 'Alt text is too long.' }, 422)) as unknown as typeof fetch;

        renderPage();
        const insp = inspector();
        fireEvent.change(within(insp).getByLabelText('Alt text'), { target: { value: 'x'.repeat(300) } });
        await act(async () => {
            fireEvent.click(within(insp).getByRole('button', { name: 'Save metadata' }));
        });

        await waitFor(() => expect(toast.error).toHaveBeenCalledWith('Alt text is too long.'));
        expect(router.reload).not.toHaveBeenCalled();
        expect(within(insp).getByLabelText('Alt text')).toHaveValue('x'.repeat(300));
        expect(within(insp).getByRole('button', { name: 'Save metadata' })).toBeEnabled();
    });

    it('resets unsaved edits when another asset is selected', () => {
        renderPage();
        fireEvent.change(within(inspector()).getByLabelText('Alt text'), { target: { value: 'draft alt' } });
        fireEvent.click(tile(pdfAsset.path));
        fireEvent.click(tile(deskAsset.path));
        expect(within(inspector()).getByLabelText('Alt text')).toHaveValue('Warm studio desk');
        expect(within(inspector()).queryByRole('button', { name: 'Save metadata' })).toBeNull();
    });
});

describe('Assets index: delete', () => {
    it('confirms with backlink warnings, deletes, and selects the next asset', async () => {
        const fetchMock = vi
            .fn()
            .mockResolvedValue(jsonResponse({ ok: true, path: deskAsset.path, message: 'Deleted studio-desk.png.' }));
        globalThis.fetch = fetchMock as unknown as typeof fetch;

        renderPage();
        fireEvent.click(screen.getByRole('button', { name: 'Delete studio-desk.png' }));

        const dialog = await screen.findByRole('alertdialog');
        expect(within(dialog).getByText(/Delete “studio-desk.png”\?/)).toBeInTheDocument();
        expect(within(dialog).getByText(/currently referenced by 2 items/)).toBeInTheDocument();
        expect(within(dialog).getByText('Hello Assets')).toBeInTheDocument();
        expect(within(dialog).getByText('Footer')).toBeInTheDocument();

        await act(async () => {
            fireEvent.click(within(dialog).getByRole('button', { name: 'Delete anyway' }));
        });

        await waitFor(() => expect(toast.success).toHaveBeenCalledWith('Deleted studio-desk.png.'));
        const [url, init] = fetchMock.mock.calls[0] as [string, RequestInit];
        expect(url).toBe('/cp/assets');
        expect(init.method).toBe('DELETE');
        expect(JSON.parse(init.body as string)).toEqual({ path: deskAsset.path, force: true });

        await waitFor(() => expect(screen.queryByRole('alertdialog')).toBeNull());
        expect(queryTile(deskAsset.path)).toBeNull();
        expect(tile(logoAsset.path)).toHaveAttribute('aria-pressed', 'true');
        expect(router.reload).toHaveBeenCalledWith({ only: ['assets', 'folders', 'summary'] });
    });

    it('uses the plain confirmation copy for unreferenced assets and can be cancelled', async () => {
        const fetchMock = vi.fn();
        globalThis.fetch = fetchMock as unknown as typeof fetch;
        renderPage({ filters: { select: logoAsset.path } });

        fireEvent.click(screen.getByRole('button', { name: 'Delete logo.svg' }));
        const dialog = await screen.findByRole('alertdialog');
        expect(
            within(dialog).getByText('This permanently removes the file and its .meta YAML sidecar from disk.'),
        ).toBeInTheDocument();
        expect(within(dialog).getByRole('button', { name: 'Delete asset' })).toBeInTheDocument();

        fireEvent.click(within(dialog).getByRole('button', { name: 'Cancel' }));
        await waitFor(() => expect(screen.queryByRole('alertdialog')).toBeNull());
        expect(fetchMock).not.toHaveBeenCalled();
        expect(tile(logoAsset.path)).toBeInTheDocument();
    });

    it('updates the backlink list when the server reports the asset is still referenced', async () => {
        globalThis.fetch = vi.fn().mockResolvedValue(
            jsonResponse(
                {
                    error: 'asset_referenced',
                    message: 'Asset is referenced.',
                    backlinks: [
                        { id: 'n1', kind: 'navigation', title: 'Main nav', contextLabel: 'Navigation · icon' },
                    ],
                    backlinkCount: 1,
                },
                409,
            ),
        ) as unknown as typeof fetch;

        renderPage({ filters: { select: logoAsset.path } });
        fireEvent.click(screen.getByRole('button', { name: 'Delete logo.svg' }));
        const dialog = await screen.findByRole('alertdialog');

        await act(async () => {
            fireEvent.click(within(dialog).getByRole('button', { name: 'Delete asset' }));
        });

        await waitFor(() => expect(within(dialog).getByText('Main nav')).toBeInTheDocument());
        expect(within(dialog).getByText(/currently referenced by 1 item\./)).toBeInTheDocument();
        expect(within(dialog).getByRole('button', { name: 'Delete anyway' })).toBeInTheDocument();
        expect(tile(logoAsset.path)).toBeInTheDocument();
        expect(toast.success).not.toHaveBeenCalled();
    });

    it('shows an error toast when deletion fails and keeps the asset', async () => {
        globalThis.fetch = vi
            .fn()
            .mockResolvedValue(jsonResponse({ message: 'Disk is read-only.' }, 500)) as unknown as typeof fetch;

        renderPage();
        fireEvent.click(screen.getByRole('button', { name: 'Delete studio-desk.png' }));
        const dialog = await screen.findByRole('alertdialog');
        await act(async () => {
            fireEvent.click(within(dialog).getByRole('button', { name: 'Delete anyway' }));
        });

        await waitFor(() => expect(toast.error).toHaveBeenCalledWith('Disk is read-only.'));
        expect(screen.getByRole('alertdialog')).toBeInTheDocument();
        expect(within(dialog).getByRole('button', { name: 'Delete anyway' })).toBeEnabled();
        expect(tile(deskAsset.path)).toBeInTheDocument();
        expect(router.reload).not.toHaveBeenCalled();
    });
});

describe('Assets index: new folder', () => {
    it('validates the name, creates a subfolder inside the current folder and navigates to it', async () => {
        const fetchMock = vi.fn().mockResolvedValue(
            jsonResponse({ ok: true, path: 'images/editorial-2026', name: 'editorial-2026', message: 'Folder created.' }),
        );
        globalThis.fetch = fetchMock as unknown as typeof fetch;

        renderPage({ filters: { folder: 'images' } });
        fireEvent.click(screen.getByRole('button', { name: 'New folder' }));

        const dialog = await screen.findByRole('dialog');
        expect(within(dialog).getByText('Create a subfolder inside images.')).toBeInTheDocument();

        // Blank name is rejected client-side
        fireEvent.change(within(dialog).getByLabelText('Folder name'), { target: { value: '   ' } });
        await act(async () => {
            fireEvent.click(within(dialog).getByRole('button', { name: 'Create folder' }));
        });
        expect(within(dialog).getByText('Enter a folder name.')).toBeInTheDocument();
        expect(fetchMock).not.toHaveBeenCalled();

        fireEvent.change(within(dialog).getByLabelText('Folder name'), {
            target: { value: ' editorial-2026 ' },
        });
        await act(async () => {
            fireEvent.click(within(dialog).getByRole('button', { name: 'Create folder' }));
        });

        await waitFor(() => expect(toast.success).toHaveBeenCalledWith('Folder created.'));
        const [url, init] = fetchMock.mock.calls[0] as [string, RequestInit];
        expect(url).toBe('/cp/assets/folders');
        expect(init.method).toBe('POST');
        expect(JSON.parse(init.body as string)).toEqual({ name: 'editorial-2026', parent: 'images' });
        expect(router.get).toHaveBeenCalledWith(
            '/cp/assets',
            { folder: 'images/editorial-2026' },
            expect.anything(),
        );
        await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
    });

    it('shows server errors inside the dialog and resets them when reopened', async () => {
        globalThis.fetch = vi
            .fn()
            .mockResolvedValue(jsonResponse({ message: 'A folder with that name already exists.' }, 422)) as unknown as typeof fetch;

        renderPage();
        fireEvent.click(screen.getByRole('button', { name: 'New folder' }));
        let dialog = await screen.findByRole('dialog');
        expect(within(dialog).getByText('Create a top-level folder in your asset library.')).toBeInTheDocument();

        fireEvent.change(within(dialog).getByLabelText('Folder name'), { target: { value: 'images' } });
        await act(async () => {
            fireEvent.click(within(dialog).getByRole('button', { name: 'Create folder' }));
        });
        await waitFor(() =>
            expect(within(dialog).getByText('A folder with that name already exists.')).toBeInTheDocument(),
        );
        expect(router.get).not.toHaveBeenCalled();
        expect(screen.getByRole('dialog')).toBeInTheDocument();

        fireEvent.click(within(dialog).getByRole('button', { name: 'Cancel' }));
        await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());

        fireEvent.click(screen.getByRole('button', { name: 'New folder' }));
        dialog = await screen.findByRole('dialog');
        expect(within(dialog).queryByText('A folder with that name already exists.')).toBeNull();
        expect(within(dialog).getByLabelText('Folder name')).toHaveValue('');
    });
});

describe('Assets index: permissions', () => {
    it('hides every mutating action and disables metadata inputs for read-only users', () => {
        renderPage({
            permissions: { canUpload: false, canEdit: false, canDelete: false, canCreateFolder: false },
        });

        expect(screen.queryByRole('button', { name: 'New folder' })).toBeNull();
        expect(screen.queryByRole('button', { name: 'Upload' })).toBeNull();

        const insp = inspector();
        expect(within(insp).queryByRole('button', { name: /Replace/ })).toBeNull();
        expect(within(insp).queryByRole('button', { name: /Delete/ })).toBeNull();
        expect(within(insp).getByRole('link', { name: /Download/ })).toBeInTheDocument();
        expect(within(insp).getByLabelText('Alt text')).toBeDisabled();
        expect(within(insp).getByLabelText('Caption')).toBeDisabled();
        expect(within(insp).getByLabelText('Credit')).toBeDisabled();
        expect(within(insp).queryByRole('button', { name: 'Save metadata' })).toBeNull();
    });

    it('requires both upload and edit permission to replace an asset', () => {
        const { unmount } = renderPage({ permissions: { canEdit: false } });
        expect(within(inspector()).queryByRole('button', { name: /Replace/ })).toBeNull();
        expect(screen.getByRole('button', { name: 'Upload' })).toBeInTheDocument();
        unmount();

        renderPage({ permissions: { canUpload: false } });
        expect(within(inspector()).queryByRole('button', { name: /Replace/ })).toBeNull();
        expect(within(inspector()).getByRole('button', { name: 'Delete studio-desk.png' })).toBeInTheDocument();
    });
});

describe('Assets index: focal point and crop dialogs', () => {
    it('opens the focal point dialog from the details sidebar and saves through it', async () => {
        const saved = { ...deskAsset, focalPoint: { x: 10, y: 20 }, focalPointNormalized: [0.1, 0.2] as [number, number] };
        globalThis.fetch = vi
            .fn()
            .mockResolvedValue(jsonResponse({ ok: true, asset: saved, message: 'Saved.' })) as unknown as typeof fetch;

        renderPage();
        expect(within(inspector()).getByText('30% · 70%')).toBeInTheDocument();

        fireEvent.click(within(inspector()).getByRole('button', { name: 'Focal point' }));
        const dialog = await screen.findByTestId('focal-point-dialog');
        expect(within(dialog).getByTestId('focal-point-canvas')).toBeInTheDocument();

        await act(async () => {
            fireEvent.click(within(dialog).getByRole('button', { name: 'Save focal point' }));
        });

        await waitFor(() => expect(router.reload).toHaveBeenCalledWith({ only: ['assets', 'summary'] }));
        await waitFor(() =>
            expect(tile(deskAsset.path).querySelector('img')).toHaveStyle({ objectPosition: '10% 20%' }),
        );
    });

    it('opens the focal point dialog by double-clicking raster tiles and rows, but not SVGs or documents', async () => {
        renderPage();

        fireEvent.doubleClick(tile(pdfAsset.path));
        expect(screen.queryByTestId('focal-point-dialog')).toBeNull();

        fireEvent.doubleClick(tile(logoAsset.path));
        expect(screen.queryByTestId('focal-point-dialog')).toBeNull();

        fireEvent.doubleClick(tile(deskAsset.path));
        await waitFor(() => expect(screen.getByTestId('focal-point-dialog')).toBeInTheDocument());
        fireEvent.click(screen.getByRole('button', { name: 'Close focal point dialog' }));
        await waitFor(() => expect(screen.queryByTestId('focal-point-dialog')).toBeNull());

        fireEvent.click(screen.getByRole('button', { name: 'List view' }));
        fireEvent.doubleClick(row(pdfAsset.path));
        expect(screen.queryByTestId('focal-point-dialog')).toBeNull();

        fireEvent.doubleClick(row(deskAsset.path));
        await waitFor(() => expect(screen.getByTestId('focal-point-dialog')).toBeInTheDocument());
    });

    it('opens the crop dialog from the details sidebar, selects the new image, and reloads list and counts', async () => {
        const cropped = makeAsset({
            path: 'images/studio-desk-1080x1350.png',
            filename: 'studio-desk-1080x1350.png',
            width: 1080,
            height: 1350,
            dimensions: '1080 × 1350',
        });
        globalThis.fetch = vi
            .fn()
            .mockResolvedValue(
                jsonResponse({ ok: true, path: cropped.path, asset: cropped, renamed: false }, 201),
            ) as unknown as typeof fetch;

        renderPage();

        fireEvent.click(within(inspector()).getByRole('button', { name: 'Crop' }));
        const cropDialog = await screen.findByTestId('crop-image-dialog');

        await act(async () => {
            fireEvent.click(within(cropDialog).getByRole('button', { name: 'Save as new image' }));
        });

        await waitFor(() => expect(screen.queryByTestId('crop-image-dialog')).toBeNull());
        expect(tile(cropped.path)).toHaveAttribute('aria-pressed', 'true');
        expect(router.reload).toHaveBeenCalledWith({
            only: ['assets', 'folders', 'summary', 'nav'],
        });
    });
});
