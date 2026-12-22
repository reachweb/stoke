import * as React from 'react';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { AssetField } from '@/components/fields/AssetField';
import { FocalPointEditor } from '@/components/media/FocalPointEditor';
import { MediaPickerModal } from '@/components/media/MediaPickerModal';
import { SlideoutStackHost } from '@/components/studio/SlideoutDrawer';
import { SlideoutStackProvider, useSlideoutStack } from '@/components/studio/SlideoutStackContext';
import { TooltipProvider } from '@/components/ui/tooltip';
import {
    clampFocalPoint,
    computeFocalCropRect,
    focalPercentToNormalized,
    focalToObjectPosition,
    pointerToFocalPercent,
} from '@/lib/focalPoint';
import type { ResolvedFieldDef } from '@/types/blueprint';
import type { AssetItemDto } from '@/types/media';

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
    usePage: vi.fn(() => ({ props: {} })),
}));

function makeAsset(overrides: Partial<AssetItemDto> = {}): AssetItemDto {
    return {
        path: 'images/2026/studio-desk.png',
        filename: 'studio-desk.png',
        folder: 'images/2026',
        disk: 'public',
        url: '/img/custom/images/2026/studio-desk.png?w=1600&sig=abc',
        thumbUrl: '/img/thumb/images/2026/studio-desk.png',
        previewUrl: '/cp/assets/file/images/2026/studio-desk.png',
        downloadUrl: '/cp/assets/file/images/2026/studio-desk.png?download=1',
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
        alt: 'Warm studio desk in morning sun',
        caption: 'Lisbon studio',
        credit: 'Mei Lin Wong',
        missingAlt: false,
        focalPoint: { x: 50, y: 50 },
        focalPointNormalized: [0.5, 0.5],
        updatedAt: '2026-12-18T10:00:00Z',
        updatedLabel: 'just now',
        backlinkCount: 1,
        backlinks: [
            {
                id: '01J1',
                kind: 'entry',
                title: 'Hello Assets',
                contextLabel: 'Articles · cover',
                status: 'published',
                url: '/cp/collections/articles/entries/01J1',
            },
        ],
        ...overrides,
    };
}

describe('focalPoint math helpers (T4.10)', () => {
    it('clamps coordinates strictly within 0..=100 and converts cleanly to CSS & normalized sidecar coords', () => {
        expect(clampFocalPoint({ x: -15, y: 145 })).toEqual({ x: 0, y: 100 });
        expect(clampFocalPoint({ x: Number.NaN, y: Number.POSITIVE_INFINITY })).toEqual({
            x: 50,
            y: 50,
        });
        expect(focalToObjectPosition({ x: 32.4, y: 68.7 })).toBe('32.4% 68.7%');
        expect(focalPercentToNormalized({ x: 25, y: 75 })).toEqual([0.25, 0.75]);
    });

    it('maps pointer clicks over image rect to exact clamped percentages and computes 16:9, 1:1, and 4:5 crop rects', () => {
        const rect = { left: 100, top: 50, width: 400, height: 200 };
        expect(pointerToFocalPercent(200, 150, rect)).toEqual({ x: 25, y: 50 });
        expect(pointerToFocalPercent(900, -10, rect)).toEqual({ x: 100, y: 0 });

        // 1920x1280 (3:2) cropped to 1:1 square centered near right edge (x: 80%, y: 50%)
        const squareCrop = computeFocalCropRect(1920, 1280, 1, { x: 80, y: 50 });
        expect(squareCrop.width).toBe(1280);
        expect(squareCrop.height).toBe(1280);
        expect(squareCrop.x).toBe(640); // clamped to maxX = 1920 - 1280
        expect(squareCrop.y).toBe(0);

        // 1920x1280 cropped to 16:9 widescreen near top (y: 10%)
        const wideCrop = computeFocalCropRect(1920, 1280, 16 / 9, { x: 50, y: 10 });
        expect(wideCrop.width).toBe(1920);
        expect(wideCrop.height).toBe(1080);
        expect(wideCrop.y).toBe(0);

        // 1920x1280 cropped to 4:5 portrait centered
        const portraitCrop = computeFocalCropRect(1920, 1280, 4 / 5, { x: 50, y: 50 });
        expect(portraitCrop.width).toBe(1024);
        expect(portraitCrop.height).toBe(1280);
        expect(portraitCrop.x).toBe(448);
    });
});

describe('FocalPointEditor (T4.10, frame:su27jj6i0z)', () => {
    const originalFetch = globalThis.fetch;

    afterEach(() => {
        globalThis.fetch = originalFetch;
    });

    it('updates crosshair & live 16:9/1:1/4:5 previews on pointer interaction and saves via PUT /cp/assets/meta', async () => {
        const asset = makeAsset();
        const savedAsset = makeAsset({
            alt: 'Updated alt text',
            focalPoint: { x: 25, y: 75 },
            focalPointNormalized: [0.25, 0.75],
        });
        const fetchMock = vi.fn().mockResolvedValue(
            new Response(JSON.stringify({ ok: true, asset: savedAsset, message: 'Saved.' }), {
                status: 200,
                headers: { 'Content-Type': 'application/json' },
            }),
        );
        globalThis.fetch = fetchMock as unknown as typeof fetch;

        const onSaved = vi.fn();
        render(
            <TooltipProvider>
                <FocalPointEditor
                    asset={asset}
                    canEdit
                    canDelete
                    onSaved={onSaved}
                    onCancel={vi.fn()}
                />
            </TooltipProvider>,
        );

        // Verify 16:9, 1:1, and 4:5 live crop preview tiles render
        expect(screen.getByText('16:9')).toBeInTheDocument();
        expect(screen.getByText('1:1')).toBeInTheDocument();
        expect(screen.getByText('4:5')).toBeInTheDocument();

        // Click on crosshair stage at (25%, 75%)
        const stage = screen.getByTestId('focal-point-canvas');
        vi.spyOn(stage, 'getBoundingClientRect').mockReturnValue({
            left: 0,
            top: 0,
            width: 400,
            height: 200,
            right: 400,
            bottom: 200,
            x: 0,
            y: 0,
            toJSON: () => ({}),
        });
        fireEvent.pointerDown(stage, { clientX: 100, clientY: 150, pointerId: 1 });
        fireEvent.pointerUp(stage, { clientX: 100, clientY: 150, pointerId: 1 });

        expect(screen.getByTestId('focal-point-readout')).toHaveTextContent('25% · 75%');
        expect(screen.getByTestId('focal-preview-16-9')).toHaveStyle({
            objectPosition: '25% 75%',
        });

        // Edit alt text and click Save
        const altInput = screen.getByLabelText(/alt text/i);
        fireEvent.change(altInput, { target: { value: 'Updated alt text' } });

        const saveBtn = screen.getByRole('button', { name: /save/i });
        await act(async () => {
            fireEvent.click(saveBtn);
        });

        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledTimes(1);
        });
        expect(fetchMock.mock.calls[0][0]).toBe('/cp/assets/meta');
        const sentBody = JSON.parse(String(fetchMock.mock.calls[0][1]?.body)) as {
            path: string;
            alt: string;
            focalPoint: { x: number; y: number };
        };
        expect(sentBody.path).toBe('images/2026/studio-desk.png');
        expect(sentBody.alt).toBe('Updated alt text');
        expect(sentBody.focalPoint).toEqual({ x: 25, y: 75 });
        expect(onSaved).toHaveBeenCalledWith(savedAsset);
    });
});

describe('MediaPickerModal (T4.10, frame:7fnqylbs1z)', () => {
    const originalFetch = globalThis.fetch;

    afterEach(() => {
        globalThis.fetch = originalFetch;
    });

    it('loads assets at z-[110], allows selecting & editing alt text, and invokes onSelect on Insert', async () => {
        const assetA = makeAsset({ path: 'images/hero.png', filename: 'hero.png', alt: 'Old alt' });
        const assetB = makeAsset({ path: 'images/portrait.png', filename: 'portrait.png' });
        const updatedA = makeAsset({
            path: 'images/hero.png',
            filename: 'hero.png',
            alt: 'Fresh alt text',
        });

        const fetchMock = vi.fn().mockImplementation(async (input: RequestInfo | URL, init?: RequestInit) => {
            const url = String(input);
            if (init?.method === 'PUT' && url.includes('/cp/assets/meta')) {
                return new Response(JSON.stringify({ ok: true, asset: updatedA }), {
                    status: 200,
                    headers: { 'Content-Type': 'application/json' },
                });
            }
            return new Response(
                JSON.stringify({
                    assets: [assetA, assetB],
                    folders: [
                        {
                            path: 'images',
                            name: 'images',
                            depth: 0,
                            directCount: 2,
                            totalCount: 2,
                            children: [],
                        },
                    ],
                    filters: { folder: '', q: '', mime: 'all', sort: 'newest', select: null },
                    summary: {
                        totalFiles: 2,
                        folderFiles: 2,
                        totalBytes: 500000,
                        totalSizeLabel: '488 KB',
                        folderBytes: 500000,
                        folderSizeLabel: '488 KB',
                        missingAltCount: 0,
                        diskRootLabel: 'public/assets',
                    },
                    permissions: {
                        canUpload: true,
                        canEdit: true,
                        canDelete: true,
                        canCreateFolder: true,
                    },
                    limits: {
                        maxUploadBytes: 5242880,
                        maxUploadLabel: '5.0 MB',
                        maxWidth: 4096,
                        maxHeight: 4096,
                        maxMegapixels: 25,
                        allowedMimeTypes: ['image/png'],
                    },
                }),
                { status: 200, headers: { 'Content-Type': 'application/json' } },
            );
        });
        globalThis.fetch = fetchMock as unknown as typeof fetch;

        const onSelect = vi.fn();
        const onOpenChange = vi.fn();

        render(
            <MediaPickerModal
                open
                onOpenChange={onOpenChange}
                mode="single"
                acceptMime="images"
                onSelect={onSelect}
            />,
        );

        const dialog = screen.getByTestId('media-picker-modal');
        expect(dialog.className).toContain('z-[110]');

        await waitFor(() => {
            expect(
                document.querySelector('[data-asset-card="images/hero.png"]'),
            ).toBeInTheDocument();
        });

        fireEvent.click(document.querySelector('[data-asset-card="images/hero.png"]')!);
        const altInput = screen.getByLabelText(/alt text/i);
        fireEvent.change(altInput, { target: { value: 'Fresh alt text' } });

        await act(async () => {
            fireEvent.click(screen.getByRole('button', { name: /insert image/i }));
        });

        await waitFor(() => {
            expect(onSelect).toHaveBeenCalledWith([updatedA]);
        });
        expect(onOpenChange).toHaveBeenCalledWith(false);
    });
});

describe('MediaPickerModal inside a slideout', () => {
    const originalFetch = globalThis.fetch;

    afterEach(() => {
        globalThis.fetch = originalFetch;
    });

    function CoverField() {
        const [value, setValue] = React.useState<string | null>(null);
        return (
            <AssetField
                field={{ handle: 'cover', display: 'Cover', type: 'asset', config: {} }}
                name="data.cover"
                id="cover"
                value={value}
                onChange={(next) => setValue(next as string | null)}
                context={{ site: 'default' }}
            />
        );
    }

    function OpenSlideout() {
        const { openCustomSlideout } = useSlideoutStack();
        return (
            <button
                type="button"
                onClick={() =>
                    openCustomSlideout({ title: 'Term', renderContent: () => <CoverField /> })
                }
            >
                Open
            </button>
        );
    }

    it('accepts clicks, takes and returns focus, and closes alone on Escape', async () => {
        const asset = makeAsset();
        globalThis.fetch = vi.fn().mockImplementation(
            async () =>
                new Response(
                    JSON.stringify({
                        assets: [asset],
                        folders: [],
                        summary: { totalFiles: 1 },
                        permissions: { canUpload: true, canEdit: true },
                    }),
                    { status: 200, headers: { 'Content-Type': 'application/json' } },
                ),
        ) as unknown as typeof fetch;
        render(
            <TooltipProvider>
                <SlideoutStackProvider>
                    <OpenSlideout />
                    <SlideoutStackHost />
                </SlideoutStackProvider>
            </TooltipProvider>,
        );
        fireEvent.click(screen.getByRole('button', { name: 'Open' }));
        const choose = (await screen.findByText('Choose from library')).closest('button')!;
        choose.focus();
        fireEvent.click(choose);

        const picker = await screen.findByTestId('media-picker-modal');
        // The slideout is modal, so <body> has `pointer-events: none`; the picker must opt back in.
        expect(document.body.style.pointerEvents).toBe('none');
        await waitFor(() => expect(picker.style.pointerEvents).toBe('auto'));
        await waitFor(() => expect(screen.getByLabelText('Search assets')).toHaveFocus());

        fireEvent.keyDown(document.activeElement!, { key: 'Escape' });
        await waitFor(() => expect(screen.queryByTestId('media-picker-modal')).toBeNull());
        await waitFor(() => expect(choose).toHaveFocus());

        fireEvent.click(choose);
        const card = await waitFor(() => {
            const found = document.querySelector(`[data-asset-card="${asset.path}"]`);
            expect(found).not.toBeNull();
            return found!;
        });
        fireEvent.click(card);
        fireEvent.click(screen.getByRole('button', { name: 'Select asset' }));
        await waitFor(() => expect(screen.queryByTestId('media-picker-modal')).toBeNull());
        // The button that opened the picker is gone, so focus goes to the chosen asset's card.
        await waitFor(() =>
            expect(document.activeElement).toHaveAccessibleName(/studio-desk\.png/),
        );
        expect(screen.getByRole('dialog', { name: 'Term' })).toBeInTheDocument();
    });
});

describe('AssetField (T4.10 single & multi-asset sortable + slideout focal trigger)', () => {
    const originalFetch = globalThis.fetch;

    beforeEach(() => {
        globalThis.fetch = vi.fn() as unknown as typeof fetch;
    });

    afterEach(() => {
        globalThis.fetch = originalFetch;
    });

    it('renders single hydrated asset, opens SlideoutDrawer FocalPointEditor, and supports direct drop upload', async () => {
        const asset = makeAsset();
        const uploadedAsset = makeAsset({
            path: 'images/new-cover.png',
            filename: 'new-cover.png',
        });
        globalThis.fetch = vi.fn().mockResolvedValue(
            new Response(
                JSON.stringify({
                    ok: true,
                    url: uploadedAsset.url,
                    path: uploadedAsset.path,
                    asset: uploadedAsset,
                }),
                { status: 201, headers: { 'Content-Type': 'application/json' } },
            ),
        ) as unknown as typeof fetch;

        const onChange = vi.fn();
        const fieldDef: ResolvedFieldDef = {
            handle: 'cover',
            display: 'Cover Image',
            type: 'asset',
            required: false,
            localizable: false,
            width: 100,
            isMultiple: false,
            validate: [],
            config: { max_files: 1 },
        };

        const { rerender } = render(
            <TooltipProvider>
                <SlideoutStackProvider>
                    <AssetField
                        field={fieldDef}
                        name="data.cover"
                        id="field-cover"
                        value={asset.path}
                        onChange={onChange}
                        context={{
                            site: 'default',
                            assetsByPath: { [asset.path]: asset },
                        }}
                    />
                    <SlideoutStackHost />
                </SlideoutStackProvider>
            </TooltipProvider>,
        );

        expect(screen.getByText('studio-desk.png')).toBeInTheDocument();

        // Click Focal button -> opens FocalPointEditor inside SlideoutDrawer
        fireEvent.click(screen.getByRole('button', { name: /edit focal point/i }));
        await waitFor(() => {
            expect(screen.getByTestId('focal-point-canvas')).toBeInTheDocument();
        });

        // Close Slideout before interacting with underlying field controls
        fireEvent.click(screen.getByRole('button', { name: /close slideout/i }));
        await waitFor(() => {
            expect(screen.queryByTestId('focal-point-canvas')).not.toBeInTheDocument();
        });

        // Remove asset -> emits null
        fireEvent.click(screen.getByRole('button', { name: /remove studio-desk\.png/i }));
        expect(onChange).toHaveBeenCalledWith(null);

        // Render empty dropzone and drop a file directly
        rerender(
            <TooltipProvider>
                <SlideoutStackProvider>
                    <AssetField
                        field={fieldDef}
                        name="data.cover"
                        id="field-cover"
                        value={null}
                        onChange={onChange}
                        context={{ site: 'default', assetsByPath: {} }}
                    />
                    <SlideoutStackHost />
                </SlideoutStackProvider>
            </TooltipProvider>,
        );

        const dropzone = document.querySelector<HTMLElement>('[data-asset-dropzone="cover"]')!;
        const file = new File(['png'], 'new-cover.png', { type: 'image/png' });
        await act(async () => {
            fireEvent.drop(dropzone, {
                dataTransfer: { files: [file], types: ['Files'] },
            });
        });

        await waitFor(() => {
            expect(onChange).toHaveBeenCalledWith('images/new-cover.png');
        });
    });

    it('renders multi-asset sortable cards with reorder handles and removes individual items', () => {
        const assetA = makeAsset({ path: 'images/a.png', filename: 'a.png' });
        const assetB = makeAsset({ path: 'images/b.png', filename: 'b.png' });
        const onChange = vi.fn();

        const multiField: ResolvedFieldDef = {
            handle: 'gallery',
            display: 'Gallery',
            type: 'asset',
            required: false,
            localizable: false,
            width: 100,
            isMultiple: true,
            validate: [],
            config: { max_files: 5 },
        };

        render(
            <TooltipProvider>
                <AssetField
                    field={multiField}
                    name="data.gallery"
                    id="field-gallery"
                    value={[assetA.path, assetB.path]}
                    onChange={onChange}
                    context={{
                        site: 'default',
                        assetsByPath: {
                            [assetA.path]: assetA,
                            [assetB.path]: assetB,
                        },
                    }}
                />
            </TooltipProvider>,
        );

        expect(screen.getByRole('button', { name: /reorder a\.png/i })).toBeInTheDocument();
        expect(screen.getByRole('button', { name: /reorder b\.png/i })).toBeInTheDocument();
        expect(screen.getByText('2 / 5')).toBeInTheDocument();

        fireEvent.click(screen.getByRole('button', { name: /remove a\.png/i }));
        expect(onChange).toHaveBeenCalledWith(['images/b.png']);
    });
});
