import * as React from 'react';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { toast } from 'sonner';
import { AssetField } from '@/components/fields/AssetField';
import { AssetDetailsPanel } from '@/components/media/AssetDetailsPanel';
import { CropImageDialog } from '@/components/media/CropImageDialog';
import { FocalPointDialog } from '@/components/media/FocalPointDialog';
import { MediaPickerModal } from '@/components/media/MediaPickerModal';
import { SlideoutStackHost } from '@/components/studio/SlideoutDrawer';
import { SlideoutStackProvider, useSlideoutStack } from '@/components/studio/SlideoutStackContext';
import { TooltipProvider } from '@/components/ui/tooltip';
import { usePage } from '@inertiajs/react';
import {
    clampFocalPoint,
    computeEffectiveCropOutputSize,
    computeFocalCropRect,
    computeInitialCropRect,
    filterCoverPresets,
    focalCropRectToImageStyle,
    focalPercentToNormalized,
    focalToObjectPosition,
    isCroppableRasterAsset,
    isFocalPointSupported,
    moveCropRect,
    pointerToFocalPercent,
    resizeCropRectByDelta,
    resizeCropRectFree,
    resizeCropRectLocked,
    resolveOrientedDimensions,
} from '@/lib/focalPoint';
import type { ResolvedFieldDef } from '@/types/blueprint';
import type { SharedMediaPreset } from '@/types/inertia';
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

const SITE_PRESETS: SharedMediaPreset[] = [
    { name: 'hero', width: 1920, height: 1080, fit: 'cover' },
    { name: 'card', width: 800, height: 600, fit: 'cover' },
    { name: 'og', width: 1200, height: 630, fit: 'cover' },
    { name: 'thumb', width: 320, height: 320, fit: 'cover' },
    // Non-cover or partial presets must be excluded from cover preset lists.
    { name: 'contain_only', width: 1600, height: 900, fit: 'contain' },
    { name: 'width_only', width: 1200, height: null, fit: 'cover' },
];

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

function mockElementRect(el: Element, rect: Partial<DOMRect>) {
    const full: DOMRect = {
        left: 0,
        top: 0,
        width: 400,
        height: 200,
        right: (rect.left ?? 0) + (rect.width ?? 400),
        bottom: (rect.top ?? 0) + (rect.height ?? 200),
        x: rect.left ?? 0,
        y: rect.top ?? 0,
        toJSON: () => ({}),
        ...rect,
    };
    return vi.spyOn(el, 'getBoundingClientRect').mockReturnValue(full);
}

describe('focalPoint and crop math helpers (T4.10 & V2.5)', () => {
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
        expect(squareCrop.x).toBe(640);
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

    it('computes never-enlarged output sizes, EXIF dimension reconciliation, crop resize limits, and codec gates', () => {
        // Never enlarge: Hero 1920x1080 on 1600x1600 -> 1600x900
        expect(computeEffectiveCropOutputSize(1920, 1080, 1600, 1600)).toEqual({
            width: 1600,
            height: 900,
            capped: true,
            constrainedBy: 'width',
        });
        // Story 1080x1920 on 1600x1600 -> 900x1600
        expect(computeEffectiveCropOutputSize(1080, 1920, 1600, 1600)).toEqual({
            width: 900,
            height: 1600,
            capped: true,
            constrainedBy: 'height',
        });
        // Portrait 1080x1350 fits inside 1600x1600 without capping
        expect(computeEffectiveCropOutputSize(1080, 1350, 1600, 1600)).toEqual({
            width: 1080,
            height: 1350,
            capped: false,
            constrainedBy: null,
        });

        // EXIF-rotated photo: sidecar has unrotated 1200x800, browser img reports natural 800x1200
        expect(resolveOrientedDimensions(1200, 800, 800, 1200)).toEqual({
            width: 800,
            height: 1200,
        });
        // Scaled preview (800x600) matching sidecar orientation (1600x1200) keeps full sidecar dims
        expect(resolveOrientedDimensions(1600, 1200, 800, 600)).toEqual({
            width: 1600,
            height: 1200,
        });

        // Initial crop centers on focal point and clamps
        const initial = computeInitialCropRect(1600, 1600, 4 / 5, { x: 90, y: 50 });
        expect(initial.width).toBeCloseTo(0.8, 5);
        expect(initial.height).toBeCloseTo(1.0, 5);
        expect(initial.x).toBeCloseTo(0.2, 5);

        // Moving clamps inside [0, 1]
        expect(moveCropRect(initial, 0.5, 0.5).x).toBeCloseTo(0.2, 5);
        expect(moveCropRect(initial, -0.5, -0.5).x).toBeCloseTo(0, 5);

        // Locked resize enforces minimum crop >= output size (1080x1350 on 1600x1600 -> width >= 0.675)
        const shrunk = resizeCropRectLocked(initial, 'se', 0.3, 0.3, 1600, 1600, 4 / 5, 1080, 1350);
        expect(shrunk.width * 1600).toBeGreaterThanOrEqual(1079.5);
        expect(shrunk.height * 1600).toBeGreaterThanOrEqual(1349.5);

        // Free resize changes only dragged side
        const free = resizeCropRectFree(
            { x: 0.1, y: 0.1, width: 0.5, height: 0.5 },
            'e',
            0.8,
            0.4,
            1000,
            1000,
        );
        expect(free.x).toBeCloseTo(0.1, 5);
        expect(free.width).toBeCloseTo(0.7, 5);
        expect(free.height).toBeCloseTo(0.5, 5);

        // Keyboard delta resize respects min size
        const kbSmall = resizeCropRectByDelta(initial, -0.5, 1600, 1600, 4 / 5, 1080, 1350);
        expect(kbSmall.width * 1600).toBeGreaterThanOrEqual(1079.5);

        // Filter cover presets excludes contain and missing dims
        expect(filterCoverPresets(SITE_PRESETS).map((p) => p.name)).toEqual([
            'hero',
            'card',
            'og',
            'thumb',
        ]);

        // Codec gates: Crop only JPEG/PNG/WebP; Focal only raster (not SVG/PDF)
        expect(isCroppableRasterAsset(makeAsset({ mimeType: 'image/jpeg', filename: 'a.jpg' }))).toBe(true);
        expect(isCroppableRasterAsset(makeAsset({ mimeType: 'image/png', filename: 'a.png' }))).toBe(true);
        expect(isCroppableRasterAsset(makeAsset({ mimeType: 'image/webp', filename: 'a.webp' }))).toBe(true);
        expect(isCroppableRasterAsset(makeAsset({ mimeType: 'image/gif', filename: 'a.gif' }))).toBe(false);
        expect(isCroppableRasterAsset(makeAsset({ mimeType: 'image/avif', filename: 'a.avif' }))).toBe(false);
        expect(isCroppableRasterAsset(makeAsset({ mimeType: 'image/svg+xml', filename: 'a.svg', isSvg: true, isRaster: false }))).toBe(false);

        expect(isFocalPointSupported(makeAsset({ mimeType: 'image/gif', isRaster: true, isSvg: false }))).toBe(true);
        expect(isFocalPointSupported(makeAsset({ mimeType: 'image/svg+xml', isRaster: false, isSvg: true }))).toBe(false);
        expect(isFocalPointSupported(makeAsset({ mimeType: 'application/pdf', isImage: false, isRaster: false }))).toBe(false);
    });
});

describe('FocalPointDialog (V2.5, frame:v759165x9i & frame:01dtk1jhhz)', () => {
    const originalFetch = globalThis.fetch;

    beforeEach(() => {
        vi.mocked(usePage).mockReturnValue({
            props: { mediaPresets: SITE_PRESETS },
        } as unknown as ReturnType<typeof usePage>);
    });

    afterEach(() => {
        globalThis.fetch = originalFetch;
        vi.mocked(usePage).mockReturnValue({ props: {} } as unknown as ReturnType<typeof usePage>);
    });

    it('renders only focal controls and previews (no alt/caption/credit/used-in/delete) and sends ONLY path + focalPoint', async () => {
        const asset = makeAsset({ width: 1600, height: 1600, focalPoint: { x: 50, y: 50 } });
        const savedAsset = makeAsset({
            width: 1600,
            height: 1600,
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
        const onOpenChange = vi.fn();

        render(
            <TooltipProvider>
                <FocalPointDialog
                    open
                    onOpenChange={onOpenChange}
                    asset={asset}
                    canEdit
                    onSaved={onSaved}
                />
            </TooltipProvider>,
        );

        const dialog = screen.getByTestId('focal-point-dialog');
        // Must NOT contain alt text, caption, credit, used-in, or delete controls
        expect(within(dialog).queryByLabelText(/alt text/i)).toBeNull();
        expect(within(dialog).queryByLabelText(/caption/i)).toBeNull();
        expect(within(dialog).queryByLabelText(/credit/i)).toBeNull();
        expect(within(dialog).queryByText(/used in/i)).toBeNull();
        expect(within(dialog).queryByRole('button', { name: /delete/i })).toBeNull();

        // Site presets from config/stoke.yaml (cover with both dims only) + Common shapes
        const siteSection = within(dialog).getByTestId('focal-site-presets');
        expect(within(siteSection).getByText('Hero')).toBeInTheDocument();
        expect(within(siteSection).getByText('Card')).toBeInTheDocument();
        expect(within(siteSection).getByText('OG')).toBeInTheDocument();
        expect(within(siteSection).getByText('Thumb')).toBeInTheDocument();
        expect(within(siteSection).queryByText(/contain/i)).toBeNull();
        expect(within(siteSection).queryByText(/width/i)).toBeNull();

        const commonSection = within(dialog).getByTestId('focal-common-shapes');
        expect(within(commonSection).getByText('Portrait')).toBeInTheDocument();
        expect(within(commonSection).getByText('4:5')).toBeInTheDocument();
        expect(within(commonSection).getByText('Story')).toBeInTheDocument();
        expect(within(commonSection).getByText('9:16')).toBeInTheDocument();
        expect(within(commonSection).getByText('Banner')).toBeInTheDocument();
        expect(within(commonSection).getByText('21:9')).toBeInTheDocument();

        // Click on the image at (25%, 75%)
        const stage = within(dialog).getByTestId('focal-point-canvas');
        const stageImg = stage.querySelector('img')!;
        mockElementRect(stageImg, { left: 100, top: 50, width: 400, height: 400 });

        fireEvent.pointerDown(stage, { clientX: 200, clientY: 350, pointerId: 1 });
        fireEvent.pointerUp(stage, { clientX: 200, clientY: 350, pointerId: 1 });

        expect(within(dialog).getByTestId('focal-point-readout')).toHaveTextContent('25% · 75%');

        await act(async () => {
            fireEvent.click(within(dialog).getByRole('button', { name: /save focal point/i }));
        });

        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledTimes(1);
        });
        expect(fetchMock.mock.calls[0][0]).toBe('/cp/assets/meta');
        const sentBody = JSON.parse(String(fetchMock.mock.calls[0][1]?.body)) as Record<
            string,
            unknown
        >;
        // Strictly path + focalPoint; omitted fields must NOT be present in the JSON payload.
        expect(Object.keys(sentBody).sort()).toEqual(['focalPoint', 'path']);
        expect(sentBody.path).toBe('images/2026/studio-desk.png');
        expect(sentBody.focalPoint).toEqual({ x: 25, y: 75 });
        expect(onSaved).toHaveBeenCalledWith(savedAsset);
        expect(onOpenChange).toHaveBeenCalledWith(false);
    });

    it('Bug 1 regression: shows whole uncropped tall image and measures clicks against the <img> rect itself', () => {
        // Tall 600x1800 portrait image: previously `max-h-[300px] object-cover` cropped top/bottom.
        const tallAsset = makeAsset({ width: 600, height: 1800, focalPoint: { x: 50, y: 50 } });
        render(
            <TooltipProvider>
                <FocalPointDialog open onOpenChange={vi.fn()} asset={tallAsset} canEdit />
            </TooltipProvider>,
        );

        const stage = screen.getByTestId('focal-point-canvas');
        const img = stage.querySelector('img')!;
        // Must NOT crop the source canvas via object-cover or max-h-[300px]
        expect(img.className).not.toContain('object-cover');
        expect(img.className).not.toContain('max-h-[300px]');

        // Give outer stage wrapper a DIFFERENT bounding box from the <img> itself to prove
        // clicks are measured strictly against the <img> element.
        mockElementRect(stage, { left: 0, top: 0, width: 400, height: 400 });
        mockElementRect(img, { left: 140, top: 20, width: 120, height: 360 });

        // Click near top-left of the actual <img> (10% X = 152, 5% Y = 38)
        fireEvent.pointerDown(stage, { clientX: 152, clientY: 38, pointerId: 1 });
        fireEvent.pointerUp(stage, { clientX: 152, clientY: 38, pointerId: 1 });

        expect(screen.getByTestId('focal-point-readout')).toHaveTextContent('10% · 5%');

        // Click near very bottom of tall <img> (90% X = 248, 95% Y = 362)
        fireEvent.pointerDown(stage, { clientX: 248, clientY: 362, pointerId: 1 });
        fireEvent.pointerUp(stage, { clientX: 248, clientY: 362, pointerId: 1 });

        expect(screen.getByTestId('focal-point-readout')).toHaveTextContent('90% · 95%');
    });

    it('Bug 2 regression: draws previews via computeFocalCropRect instead of CSS object-position', () => {
        // 1600x1600 photo with focal point at (46%, 40%) rendered into Banner 21:9.
        // Server compute_geometry centers the 1600x685.71 crop at y=640 -> crop.y = 297.14.
        // CSS object-position: 46% 40% would place the crop at 0.40 * (1600 - 685.71) = 365.71 (WRONG).
        const asset = makeAsset({ width: 1600, height: 1600, focalPoint: { x: 46, y: 40 } });
        render(
            <TooltipProvider>
                <FocalPointDialog open onOpenChange={vi.fn()} asset={asset} canEdit />
            </TooltipProvider>,
        );

        const bannerImg = screen.getByTestId('focal-preview-shape-banner');
        const expected = focalCropRectToImageStyle(1600, 1600, 21 / 9, { x: 46, y: 40 });
        expect(bannerImg.style.objectPosition).toBe('');
        expect(bannerImg.style.position).toBe('absolute');
        expect(Number.parseFloat(bannerImg.style.width)).toBeCloseTo(
            Number.parseFloat(String(expected.width)),
            3,
        );
        expect(Number.parseFloat(bannerImg.style.height)).toBeCloseTo(
            Number.parseFloat(String(expected.height)),
            3,
        );
        expect(Number.parseFloat(bannerImg.style.left)).toBeCloseTo(
            Number.parseFloat(String(expected.left)),
            3,
        );
        expect(Number.parseFloat(bannerImg.style.top)).toBeCloseTo(
            Number.parseFloat(String(expected.top)),
            3,
        );
        // Verify top offset differs materially from naive CSS object-position: 46% 40% (-53.33%)
        expect(Number.parseFloat(bannerImg.style.top)).toBeCloseTo(-43.2945, 2);
    });

    it('handles sites with zero cover presets and supports keyboard arrows, Shift+arrows, Cmd+S, and unsaved guard', async () => {
        const asset = makeAsset({ focalPoint: { x: 50, y: 50 } });
        const fetchMock = vi.fn().mockResolvedValue(
            new Response(
                JSON.stringify({
                    ok: true,
                    asset: makeAsset({ focalPoint: { x: 62, y: 48 } }),
                }),
                { status: 200, headers: { 'Content-Type': 'application/json' } },
            ),
        );
        globalThis.fetch = fetchMock as unknown as typeof fetch;

        const onOpenChange = vi.fn();
        render(
            <TooltipProvider>
                <FocalPointDialog
                    open
                    onOpenChange={onOpenChange}
                    asset={asset}
                    presets={[]}
                    canEdit
                />
            </TooltipProvider>,
        );

        // No "Sizes on this site" when site has no cover presets; Common shapes still visible
        expect(screen.queryByTestId('focal-site-presets')).toBeNull();
        expect(screen.getByTestId('focal-common-shapes')).toBeInTheDocument();

        const handle = screen.getByTestId('focal-point-handle');
        // ArrowRight (+2%), Shift+ArrowRight (+10%), ArrowUp (-2%) -> 62% · 48%
        fireEvent.keyDown(handle, { key: 'ArrowRight' });
        fireEvent.keyDown(handle, { key: 'ArrowRight', shiftKey: true });
        fireEvent.keyDown(handle, { key: 'ArrowUp' });
        expect(screen.getByTestId('focal-point-readout')).toHaveTextContent('62% · 48%');

        // Clicking Cancel while dirty triggers unsaved-changes AlertDialog
        fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
        expect(await screen.findByText('Discard unsaved changes?')).toBeInTheDocument();
        expect(onOpenChange).not.toHaveBeenCalled();

        // Keep editing closes the alert without closing the dialog
        fireEvent.click(screen.getByRole('button', { name: 'Keep Editing' }));
        await waitFor(() => {
            expect(screen.queryByText('Discard unsaved changes?')).toBeNull();
        });

        // Cmd+S triggers save via useSaveScope
        await act(async () => {
            fireEvent.keyDown(window, { key: 's', metaKey: true });
        });
        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledTimes(1);
        });
        expect(onOpenChange).toHaveBeenCalledWith(false);
    });
});

describe('CropImageDialog (V2.5, frame:fc2xwsrfng, frame:pla8u0szce, frame:gdbwehzl12)', () => {
    const originalFetch = globalThis.fetch;

    beforeEach(() => {
        vi.mocked(usePage).mockReturnValue({
            props: {
                mediaPresets: SITE_PRESETS,
                mediaLimits: { maxWidth: 4096, maxHeight: 4096 },
            },
        } as unknown as ReturnType<typeof usePage>);
        vi.mocked(toast.success).mockClear();
        vi.mocked(toast.error).mockClear();
    });

    afterEach(() => {
        globalThis.fetch = originalFetch;
        vi.mocked(usePage).mockReturnValue({ props: {} } as unknown as ReturnType<typeof usePage>);
    });

    it('renders site presets + common sizes, caps oversized outputs without enlarging, and supports Custom locked/unlocked', async () => {
        const asset = makeAsset({
            path: 'images/2026/olive-grove.jpg',
            filename: 'olive-grove.jpg',
            mimeType: 'image/jpeg',
            width: 1600,
            height: 1600,
            focalPoint: { x: 46, y: 40 },
        });
        const croppedResult = makeAsset({
            path: 'images/2026/olive-grove-1600x800-2.jpg',
            filename: 'olive-grove-1600x800-2.jpg',
            mimeType: 'image/jpeg',
            width: 1600,
            height: 800,
        });

        const fetchMock = vi.fn().mockResolvedValue(
            new Response(
                JSON.stringify({
                    ok: true,
                    url: croppedResult.url,
                    path: croppedResult.path,
                    alt: croppedResult.alt,
                    thumbUrl: croppedResult.thumbUrl,
                    previewUrl: croppedResult.previewUrl,
                    asset: croppedResult,
                    renamed: true,
                }),
                { status: 201, headers: { 'Content-Type': 'application/json' } },
            ),
        );
        globalThis.fetch = fetchMock as unknown as typeof fetch;

        const onCropped = vi.fn();
        const onOpenChange = vi.fn();

        render(
            <TooltipProvider>
                <CropImageDialog
                    open
                    onOpenChange={onOpenChange}
                    asset={asset}
                    onCropped={onCropped}
                />
            </TooltipProvider>,
        );

        // Hero (1920x1080) & Story (1080x1920) show never-enlarge captions
        expect(screen.getByTestId('crop-size-site-hero')).toHaveTextContent('Saves at 1600 × 900');
        expect(screen.getByTestId('crop-size-common-story')).toHaveTextContent(
            'Saves at 900 × 1600',
        );

        // Default selection is Portrait 1080x1350 -> filename defaults to olive-grove-1080x1350
        const filenameInput = screen.getByLabelText('File name') as HTMLInputElement;
        expect(filenameInput.value).toBe('olive-grove-1080x1350');

        // Selecting Hero updates default filename to capped size 1600x900
        fireEvent.click(screen.getByTestId('crop-size-site-hero'));
        expect(filenameInput.value).toBe('olive-grove-1600x900');
        expect(screen.getByTestId('crop-saves-as')).toHaveTextContent('1600 × 900, JPEG');

        // Switch to Custom and enter 2000 x 1000 -> amber warning & saves at 1600 x 800
        fireEvent.click(screen.getByTestId('crop-size-custom'));
        fireEvent.change(screen.getByLabelText('Custom width in pixels'), {
            target: { value: '2000' },
        });
        fireEvent.change(screen.getByLabelText('Custom height in pixels'), {
            target: { value: '1000' },
        });
        expect(screen.getByTestId('crop-custom-warning')).toHaveTextContent(
            'This photo is 1600 px wide, so the crop saves at 1600 × 800.',
        );
        expect(filenameInput.value).toBe('olive-grove-1600x800');

        // Unlock aspect ratio -> exposes side handles (n/s/e/w) and dragging right edge changes width
        expect(screen.queryByTestId('crop-handle-e')).toBeNull();
        fireEvent.click(screen.getByTestId('crop-aspect-lock'));
        const eastHandle = screen.getByTestId('crop-handle-e');
        const stageImg = screen.getByTestId('crop-photo-stage').querySelector('img')!;
        mockElementRect(stageImg, { left: 0, top: 0, width: 400, height: 400 });

        fireEvent.pointerDown(eastHandle, { clientX: 400, clientY: 200, pointerId: 1 });
        fireEvent.pointerMove(eastHandle, { clientX: 300, clientY: 200, pointerId: 1 });
        fireEvent.pointerUp(eastHandle, { clientX: 300, clientY: 200, pointerId: 1 });

        expect((screen.getByLabelText('Custom width in pixels') as HTMLInputElement).value).toBe(
            '1200',
        );

        // Re-lock and set 2000x1000 again before submitting so we test renamed collision toast
        fireEvent.click(screen.getByTestId('crop-aspect-lock'));
        fireEvent.change(screen.getByLabelText('Custom width in pixels'), {
            target: { value: '2000' },
        });
        fireEvent.change(screen.getByLabelText('Custom height in pixels'), {
            target: { value: '1000' },
        });

        await act(async () => {
            fireEvent.click(screen.getByRole('button', { name: /save as new image/i }));
        });

        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledTimes(1);
        });
        expect(fetchMock.mock.calls[0][0]).toBe('/cp/assets/crop');
        const sent = JSON.parse(String(fetchMock.mock.calls[0][1]?.body)) as {
            path: string;
            outputWidth: number;
            outputHeight: number;
            filename: string;
        };
        expect(sent.path).toBe('images/2026/olive-grove.jpg');
        expect(sent.outputWidth).toBe(1600);
        expect(sent.outputHeight).toBe(800);
        expect(sent.filename).toBe('olive-grove-1600x800');
        expect(toast.success).toHaveBeenCalledWith(
            'Saved as "olive-grove-1600x800-2.jpg" (name was already taken).',
        );
        expect(onCropped).toHaveBeenCalledWith(croppedResult);
        expect(onOpenChange).toHaveBeenCalledWith(false);
    });

    it('supports keyboard move/resize, EXIF-rotated dimension reconciliation, and keeps dialog open with inputs on server error', async () => {
        // Simulate unrotated sidecar (1200x800) for a phone photo whose oriented display is 800x1200
        const rotatedAsset = makeAsset({
            path: 'images/phone.jpg',
            filename: 'phone.jpg',
            mimeType: 'image/jpeg',
            width: 1200,
            height: 800,
            focalPoint: { x: 50, y: 50 },
        });

        globalThis.fetch = vi.fn().mockResolvedValue(
            new Response(JSON.stringify({ message: 'Crop failed on server.' }), {
                status: 422,
                headers: { 'Content-Type': 'application/json' },
            }),
        ) as unknown as typeof fetch;

        const onOpenChange = vi.fn();
        render(
            <TooltipProvider>
                <CropImageDialog open onOpenChange={onOpenChange} asset={rotatedAsset} />
            </TooltipProvider>,
        );

        // Simulate browser loading the EXIF-rotated image (naturalWidth=800, naturalHeight=1200)
        const stageImg = screen.getByTestId('crop-photo-stage').querySelector('img')!;
        Object.defineProperty(stageImg, 'naturalWidth', { value: 800, configurable: true });
        Object.defineProperty(stageImg, 'naturalHeight', { value: 1200, configurable: true });
        fireEvent.load(stageImg);

        // Note updates to oriented 800 x 1200 and default Portrait 4:5 caps to 800 x 1000
        expect(screen.getByTestId('crop-size-note')).toHaveTextContent('This photo is 800 × 1200.');
        expect((screen.getByLabelText('File name') as HTMLInputElement).value).toBe('phone-800x1000');

        // Keyboard move & resize updates accessible valuetext
        const cropBox = screen.getByTestId('crop-selection-box');
        const beforeText = cropBox.getAttribute('aria-valuetext');
        fireEvent.keyDown(cropBox, { key: 'ArrowDown' });
        expect(cropBox.getAttribute('aria-valuetext')).not.toBe(beforeText);
        fireEvent.keyDown(cropBox, { key: '-' });
        fireEvent.keyDown(cropBox, { key: '+' });

        // Edit filename, submit, and confirm server error keeps dialog open with entered filename
        const filenameInput = screen.getByLabelText('File name') as HTMLInputElement;
        fireEvent.change(filenameInput, { target: { value: 'my-custom-name' } });

        await act(async () => {
            fireEvent.click(screen.getByRole('button', { name: /save as new image/i }));
        });

        await waitFor(() => {
            expect(toast.error).toHaveBeenCalledWith('Crop failed on server.');
        });
        expect(onOpenChange).not.toHaveBeenCalled();
        expect(filenameInput.value).toBe('my-custom-name');
    });

    it('reshapes cropRect when re-locking custom aspect ratio, caps to ceilingDims, reconciles EXIF after preset switch, and uses aria-hidden on handles', async () => {
        const squareAsset = makeAsset({
            path: 'images/square.jpg',
            filename: 'square.jpg',
            mimeType: 'image/jpeg',
            width: 1600,
            height: 1600,
            focalPoint: { x: 50, y: 50 },
        });
        const created = makeAsset({
            path: 'images/square-1600x800.jpg',
            filename: 'square-1600x800.jpg',
            mimeType: 'image/jpeg',
            width: 1600,
            height: 800,
        });

        const fetchMock = vi.fn().mockResolvedValue(
            new Response(
                JSON.stringify({ ok: true, path: created.path, asset: created, renamed: false }),
                { status: 201, headers: { 'Content-Type': 'application/json' } },
            ),
        );
        globalThis.fetch = fetchMock as unknown as typeof fetch;

        const { unmount } = render(
            <TooltipProvider>
                <CropImageDialog
                    open
                    onOpenChange={vi.fn()}
                    asset={squareAsset}
                    maxWidth={4096}
                    maxHeight={4096}
                />
            </TooltipProvider>,
        );

        // Fix #10: Decorative handles use aria-hidden="true" (never role="presentation" + aria-label)
        const seHandle = screen.getByTestId('crop-handle-se');
        expect(seHandle).toHaveAttribute('aria-hidden', 'true');
        expect(seHandle).not.toHaveAttribute('role');
        expect(seHandle).not.toHaveAttribute('aria-label');

        // Fix #1 & #2: Switch to Custom, unlock, enter 5000x2500 (exceeds maxWidth=4096 and photo=1600),
        // then re-lock -> Save stays enabled, caps to 1600x800, and cropRect reshapes to 2:1 (no stretch!)
        fireEvent.click(screen.getByTestId('crop-size-custom'));
        fireEvent.click(screen.getByTestId('crop-aspect-lock')); // unlock
        fireEvent.change(screen.getByLabelText('Custom width in pixels'), {
            target: { value: '5000' },
        });
        fireEvent.change(screen.getByLabelText('Custom height in pixels'), {
            target: { value: '2500' },
        });
        fireEvent.click(screen.getByTestId('crop-aspect-lock')); // re-lock -> must reshape cropRect to 2:1

        const saveBtn = screen.getByRole('button', { name: /save as new image/i });
        expect(saveBtn).toBeEnabled();
        expect(screen.getByTestId('crop-saves-as')).toHaveTextContent('1600 × 800, JPEG');

        await act(async () => {
            fireEvent.click(saveBtn);
        });
        await waitFor(() => expect(fetchMock).toHaveBeenCalledTimes(1));

        const sent = JSON.parse(String(fetchMock.mock.calls[0][1]?.body)) as {
            crop: { x: number; y: number; width: number; height: number };
            outputWidth: number;
            outputHeight: number;
        };
        expect(sent.outputWidth).toBe(1600);
        expect(sent.outputHeight).toBe(800);
        // Source is 1600x1600, so normalized crop aspect ratio matches pixel aspect ratio directly.
        const sentAspect = sent.crop.width / sent.crop.height;
        expect(sentAspect).toBeCloseTo(2.0, 2);

        unmount();

        // Fix #2 (server maxWidth/maxHeight smaller than source photo): caps to 2048x2048
        const hugeAsset = makeAsset({
            path: 'images/huge.jpg',
            filename: 'huge.jpg',
            mimeType: 'image/jpeg',
            width: 3000,
            height: 3000,
        });
        const { unmount: unmountHuge } = render(
            <TooltipProvider>
                <CropImageDialog
                    open
                    onOpenChange={vi.fn()}
                    asset={hugeAsset}
                    maxWidth={2048}
                    maxHeight={2048}
                />
            </TooltipProvider>,
        );
        fireEvent.click(screen.getByTestId('crop-size-custom'));
        fireEvent.change(screen.getByLabelText('Custom width in pixels'), {
            target: { value: '2500' },
        });
        fireEvent.change(screen.getByLabelText('Custom height in pixels'), {
            target: { value: '2500' },
        });
        expect(screen.getByTestId('crop-saves-as')).toHaveTextContent('2048 × 2048, JPEG');
        expect(screen.getByTestId('crop-custom-warning')).toHaveTextContent(
            'Maximum output size on this site is 2048 × 2048, so the crop saves at 2048 × 2048.',
        );
        unmountHuge();

        // Fix #3: EXIF dimension load reconciles cropRect even AFTER user already switched size presets
        const exifAsset = makeAsset({
            path: 'images/exif-late.jpg',
            filename: 'exif-late.jpg',
            mimeType: 'image/jpeg',
            width: 1200,
            height: 800,
        });
        render(
            <TooltipProvider>
                <CropImageDialog open onOpenChange={vi.fn()} asset={exifAsset} />
            </TooltipProvider>,
        );
        // Switch preset BEFORE img.onLoad fires (sets isDirty = true)
        fireEvent.click(screen.getByTestId('crop-size-common-square'));
        expect(screen.getByTestId('crop-saves-as')).toHaveTextContent('800 × 800, JPEG');

        // Browser finishes loading EXIF-rotated portrait image (800x1200)
        const stageImg = screen.getByTestId('crop-photo-stage').querySelector('img')!;
        Object.defineProperty(stageImg, 'naturalWidth', { value: 800, configurable: true });
        Object.defineProperty(stageImg, 'naturalHeight', { value: 1200, configurable: true });
        fireEvent.load(stageImg);

        expect(screen.getByTestId('crop-size-note')).toHaveTextContent('This photo is 800 × 1200.');
        expect(screen.getByTestId('crop-saves-as')).toHaveTextContent('800 × 800, JPEG');
        // On 800x1200 portrait, a 1:1 square crop spans full width (100%) and 800/1200 height (67%)
        const cropBox = screen.getByTestId('crop-selection-box');
        expect(cropBox.getAttribute('aria-valuetext')).toContain('800 by 800');
    });
});

describe('AssetDetailsPanel sidebar & format/permission gating (V2.5, frame:zg3mdsjdys)', () => {
    it('shows Focal point & Crop for JPEG/PNG/WebP with upload permission, hides Crop for GIF/AVIF/SVG or without permission', () => {
        const { rerender } = render(
            <TooltipProvider>
                <AssetDetailsPanel
                    asset={makeAsset({ mimeType: 'image/jpeg', filename: 'photo.jpg' })}
                    variant="sidebar"
                    canEdit
                    canUpload
                    canDelete
                    onOpenFocalPoint={vi.fn()}
                    onOpenCrop={vi.fn()}
                    onReplace={vi.fn()}
                    onRequestDelete={vi.fn()}
                />
            </TooltipProvider>,
        );

        expect(screen.getByRole('button', { name: 'Focal point' })).toBeInTheDocument();
        expect(screen.getByRole('button', { name: 'Crop' })).toBeInTheDocument();
        expect(screen.getByLabelText(/alt text/i)).toBeInTheDocument();
        expect(screen.getByLabelText(/caption/i)).toBeInTheDocument();
        expect(screen.getByLabelText(/credit/i)).toBeInTheDocument();
        expect(screen.getByRole('button', { name: /delete photo\.jpg/i })).toBeInTheDocument();

        // Without upload permission -> Crop hidden, Focal point stays
        rerender(
            <TooltipProvider>
                <AssetDetailsPanel
                    asset={makeAsset({ mimeType: 'image/jpeg', filename: 'photo.jpg' })}
                    variant="sidebar"
                    canEdit
                    canUpload={false}
                    canDelete={false}
                    onOpenFocalPoint={vi.fn()}
                    onOpenCrop={vi.fn()}
                />
            </TooltipProvider>,
        );
        expect(screen.getByRole('button', { name: 'Focal point' })).toBeInTheDocument();
        expect(screen.queryByRole('button', { name: 'Crop' })).toBeNull();

        // GIF -> Focal point shown, Crop hidden
        rerender(
            <TooltipProvider>
                <AssetDetailsPanel
                    asset={makeAsset({ mimeType: 'image/gif', filename: 'loop.gif' })}
                    variant="sidebar"
                    canEdit
                    canUpload
                    onOpenFocalPoint={vi.fn()}
                    onOpenCrop={vi.fn()}
                />
            </TooltipProvider>,
        );
        expect(screen.getByRole('button', { name: 'Focal point' })).toBeInTheDocument();
        expect(screen.queryByRole('button', { name: 'Crop' })).toBeNull();

        // AVIF -> Focal point shown, Crop hidden
        rerender(
            <TooltipProvider>
                <AssetDetailsPanel
                    asset={makeAsset({ mimeType: 'image/avif', filename: 'next.avif' })}
                    variant="sidebar"
                    canEdit
                    canUpload
                    onOpenFocalPoint={vi.fn()}
                    onOpenCrop={vi.fn()}
                />
            </TooltipProvider>,
        );
        expect(screen.getByRole('button', { name: 'Focal point' })).toBeInTheDocument();
        expect(screen.queryByRole('button', { name: 'Crop' })).toBeNull();

        // SVG -> both Focal point and Crop hidden
        rerender(
            <TooltipProvider>
                <AssetDetailsPanel
                    asset={makeAsset({
                        mimeType: 'image/svg+xml',
                        filename: 'mark.svg',
                        isSvg: true,
                        isRaster: false,
                    })}
                    variant="sidebar"
                    canEdit
                    canUpload
                    onOpenFocalPoint={vi.fn()}
                    onOpenCrop={vi.fn()}
                />
            </TooltipProvider>,
        );
        expect(screen.queryByRole('button', { name: 'Focal point' })).toBeNull();
        expect(screen.queryByRole('button', { name: 'Crop' })).toBeNull();
    });
});

describe('MediaPickerModal (T4.10 & V2.5, frame:yum0w6hnzz)', () => {
    const originalFetch = globalThis.fetch;

    afterEach(() => {
        globalThis.fetch = originalFetch;
    });

    it('loads assets at z-[110], saves alt/caption/credit, opens stacked Focal & Crop dialogs (Esc closes top only), and selects newly cropped image', async () => {
        const assetA = makeAsset({
            path: 'images/hero.png',
            filename: 'hero.png',
            alt: 'Old alt',
            caption: 'Old caption',
            credit: 'Old credit',
        });
        const assetB = makeAsset({ path: 'images/portrait.png', filename: 'portrait.png' });
        const updatedA = makeAsset({
            path: 'images/hero.png',
            filename: 'hero.png',
            alt: 'Fresh alt text',
            caption: 'Fresh caption',
            credit: 'Mei Lin Wong',
        });
        const croppedA = makeAsset({
            path: 'images/hero-1080x1350.png',
            filename: 'hero-1080x1350.png',
            width: 1080,
            height: 1350,
            alt: 'Fresh alt text',
        });

        let lastMetaPayload: Record<string, unknown> | null = null;
        const fetchMock = vi.fn().mockImplementation(async (input: RequestInfo | URL, init?: RequestInit) => {
            const url = String(input);
            if (init?.method === 'PUT' && url.includes('/cp/assets/meta')) {
                lastMetaPayload = JSON.parse(String(init.body)) as Record<string, unknown>;
                return new Response(JSON.stringify({ ok: true, asset: updatedA }), {
                    status: 200,
                    headers: { 'Content-Type': 'application/json' },
                });
            }
            if (init?.method === 'POST' && url.includes('/cp/assets/crop')) {
                return new Response(
                    JSON.stringify({
                        ok: true,
                        url: croppedA.url,
                        path: croppedA.path,
                        asset: croppedA,
                        renamed: false,
                    }),
                    { status: 201, headers: { 'Content-Type': 'application/json' } },
                );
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

        // Open Focal point dialog on top of picker -> Esc closes ONLY the Focal dialog & restores focus
        const pickerActions = screen.getByTestId('picker-preview-actions');
        const focalBtn = within(pickerActions).getByRole('button', { name: 'Focal point' });
        focalBtn.focus();
        fireEvent.click(focalBtn);
        expect(await screen.findByTestId('focal-point-dialog')).toBeInTheDocument();

        fireEvent.keyDown(document.activeElement!, { key: 'Escape' });
        await waitFor(() => {
            expect(screen.queryByTestId('focal-point-dialog')).toBeNull();
        });
        expect(screen.getByTestId('media-picker-modal')).toBeInTheDocument();
        await waitFor(() => expect(focalBtn).toHaveFocus());

        // Edit alt, caption, AND credit, then Insert image -> all 3 sent to PUT /cp/assets/meta
        fireEvent.change(screen.getByLabelText(/alt text/i), { target: { value: 'Fresh alt text' } });
        fireEvent.change(screen.getByLabelText(/caption/i), { target: { value: 'Fresh caption' } });
        fireEvent.change(screen.getByLabelText(/credit/i), { target: { value: 'Mei Lin Wong' } });

        await act(async () => {
            fireEvent.click(screen.getByRole('button', { name: /insert image/i }));
        });

        await waitFor(() => {
            expect(onSelect).toHaveBeenCalledWith([updatedA]);
        });
        expect(lastMetaPayload).toMatchObject({
            path: 'images/hero.png',
            alt: 'Fresh alt text',
            caption: 'Fresh caption',
            credit: 'Mei Lin Wong',
        });
        expect(onOpenChange).toHaveBeenCalledWith(false);
    });

    it('opens Crop dialog from MediaPickerModal with "Save and select" and selects the cropped image', async () => {
        const assetA = makeAsset({ path: 'images/hero.png', filename: 'hero.png' });
        const croppedA = makeAsset({
            path: 'images/hero-1080x1350.png',
            filename: 'hero-1080x1350.png',
            width: 1080,
            height: 1350,
        });

        globalThis.fetch = vi.fn().mockImplementation(async (input: RequestInfo | URL, init?: RequestInit) => {
            if (init?.method === 'POST' && String(input).includes('/cp/assets/crop')) {
                return new Response(
                    JSON.stringify({ ok: true, path: croppedA.path, asset: croppedA, renamed: false }),
                    { status: 201, headers: { 'Content-Type': 'application/json' } },
                );
            }
            return new Response(
                JSON.stringify({
                    assets: [assetA],
                    folders: [],
                    summary: { totalFiles: 1 },
                    permissions: { canUpload: true, canEdit: true },
                    limits: { maxWidth: 4096, maxHeight: 4096 },
                }),
                { status: 200, headers: { 'Content-Type': 'application/json' } },
            );
        }) as unknown as typeof fetch;

        const onSelect = vi.fn();
        render(
            <MediaPickerModal open onOpenChange={vi.fn()} mode="single" onSelect={onSelect} />,
        );

        await waitFor(() => {
            expect(screen.getByTestId('picker-preview-actions')).toBeInTheDocument();
        });
        const cropBtn = within(screen.getByTestId('picker-preview-actions')).getByRole('button', {
            name: 'Crop',
        });
        fireEvent.click(cropBtn);

        const cropDialog = await screen.findByTestId('crop-image-dialog');
        const saveSelectBtn = within(cropDialog).getByRole('button', { name: 'Save and select' });
        await act(async () => {
            fireEvent.click(saveSelectBtn);
        });

        await waitFor(() => {
            expect(screen.queryByTestId('crop-image-dialog')).toBeNull();
        });
        // Newly cropped asset is now selected in the picker grid and footer
        const newCard = document.querySelector('[data-asset-card="images/hero-1080x1350.png"]');
        expect(newCard).not.toBeNull();
        expect(newCard).toHaveAttribute('aria-pressed', 'true');
        expect(screen.getByText('1 selected')).toBeInTheDocument();
    });

    it('discards unsaved alt/caption/credit drafts when canceled and reopened on the same asset', async () => {
        const assetA = makeAsset({
            path: 'images/hero.png',
            filename: 'hero.png',
            alt: 'Persisted alt',
            caption: 'Persisted caption',
            credit: 'Persisted credit',
        });

        globalThis.fetch = vi.fn().mockImplementation(
            async () =>
                new Response(
                    JSON.stringify({
                        assets: [assetA],
                        folders: [],
                        summary: { totalFiles: 1 },
                        permissions: { canUpload: true, canEdit: true },
                    }),
                    { status: 200, headers: { 'Content-Type': 'application/json' } },
                ),
        ) as unknown as typeof fetch;

        const { rerender } = render(
            <MediaPickerModal
                open
                onOpenChange={vi.fn()}
                mode="single"
                selectedPaths={['images/hero.png']}
                onSelect={vi.fn()}
            />,
        );

        await waitFor(() => {
            expect((screen.getByLabelText(/alt text/i) as HTMLInputElement).value).toBe(
                'Persisted alt',
            );
        });

        fireEvent.change(screen.getByLabelText(/alt text/i), {
            target: { value: 'Abandoned draft alt' },
        });
        expect((screen.getByLabelText(/alt text/i) as HTMLInputElement).value).toBe(
            'Abandoned draft alt',
        );

        // Close without saving, then reopen on the same asset
        rerender(
            <MediaPickerModal
                open={false}
                onOpenChange={vi.fn()}
                mode="single"
                selectedPaths={['images/hero.png']}
                onSelect={vi.fn()}
            />,
        );
        rerender(
            <MediaPickerModal
                open
                onOpenChange={vi.fn()}
                mode="single"
                selectedPaths={['images/hero.png']}
                onSelect={vi.fn()}
            />,
        );

        await waitFor(() => {
            expect((screen.getByLabelText(/alt text/i) as HTMLInputElement).value).toBe(
                'Persisted alt',
            );
        });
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
        await waitFor(() =>
            expect(document.activeElement).toHaveAccessibleName(/studio-desk\.png/),
        );
        expect(screen.getByRole('dialog', { name: 'Term' })).toBeInTheDocument();
    });
});

describe('AssetField (T4.10 & V2.5, frame:gsb97bg36e)', () => {
    const originalFetch = globalThis.fetch;

    beforeEach(() => {
        globalThis.fetch = vi.fn() as unknown as typeof fetch;
    });

    afterEach(() => {
        globalThis.fetch = originalFetch;
    });

    it('renders single asset row actions, opens 480px Details slideout (no Delete) and Focal dialog, and supports direct drop upload', async () => {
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
        expect(screen.getByRole('button', { name: /focal point for studio-desk\.png/i })).toBeInTheDocument();
        expect(screen.getByRole('button', { name: /crop studio-desk\.png/i })).toBeInTheDocument();
        expect(screen.getByRole('button', { name: /replace studio-desk\.png/i })).toBeInTheDocument();

        // Clicking filename opens the 480px Image Details slideout (with alt/caption/credit/used-in, NO Delete)
        fireEvent.click(screen.getByRole('button', { name: 'studio-desk.png' }));
        const slideout = await screen.findByRole('dialog', { name: 'studio-desk.png' });
        expect(slideout.className).toContain('max-w-[480px]');
        expect(within(slideout).getByLabelText(/alt text/i)).toBeInTheDocument();
        expect(within(slideout).getByLabelText(/caption/i)).toBeInTheDocument();
        expect(within(slideout).getByLabelText(/credit/i)).toBeInTheDocument();
        expect(within(slideout).getByText(/used in 1 entry/i)).toBeInTheDocument();
        expect(within(slideout).queryByRole('button', { name: /delete/i })).toBeNull();

        // Opening Focal point dialog from inside the slideout stacks on top; Esc closes ONLY Focal dialog & restores focus
        const slideoutFocalBtn = within(within(slideout).getByTestId('slideout-preview-actions')).getByRole(
            'button',
            { name: 'Focal point' },
        );
        slideoutFocalBtn.focus();
        fireEvent.click(slideoutFocalBtn);
        expect(await screen.findByTestId('focal-point-dialog')).toBeInTheDocument();

        fireEvent.keyDown(document.activeElement!, { key: 'Escape' });
        await waitFor(() => {
            expect(screen.queryByTestId('focal-point-dialog')).toBeNull();
        });
        expect(screen.getByRole('dialog', { name: 'studio-desk.png' })).toBeInTheDocument();
        await waitFor(() => expect(slideoutFocalBtn).toHaveFocus());

        // Close Slideout before interacting with underlying field controls
        fireEvent.click(screen.getByRole('button', { name: /close slideout/i }));
        await waitFor(() => {
            expect(screen.queryByRole('dialog', { name: 'studio-desk.png' })).toBeNull();
        });

        // Direct Focal point button on row opens FocalPointDialog
        fireEvent.click(screen.getByRole('button', { name: /focal point for studio-desk\.png/i }));
        expect(await screen.findByTestId('focal-point-dialog')).toBeInTheDocument();
        fireEvent.keyDown(document.activeElement!, { key: 'Escape' });
        await waitFor(() => {
            expect(screen.queryByTestId('focal-point-dialog')).toBeNull();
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

    it('renders multi-asset sortable cards, crops a single item ("Save and use") replacing only that item, and removes items', async () => {
        const assetA = makeAsset({ path: 'images/a.png', filename: 'a.png' });
        const assetB = makeAsset({ path: 'images/b.png', filename: 'b.png' });
        const croppedB = makeAsset({
            path: 'images/b-1080x1350.png',
            filename: 'b-1080x1350.png',
            width: 1080,
            height: 1350,
        });

        globalThis.fetch = vi.fn().mockResolvedValue(
            new Response(
                JSON.stringify({ ok: true, path: croppedB.path, asset: croppedB, renamed: false }),
                { status: 201, headers: { 'Content-Type': 'application/json' } },
            ),
        ) as unknown as typeof fetch;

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

        // Crop second item (b.png) -> "Save and use" replaces ONLY index 1, keeping images/a.png intact
        fireEvent.click(screen.getByRole('button', { name: /crop b\.png/i }));
        const cropDialog = await screen.findByTestId('crop-image-dialog');
        await act(async () => {
            fireEvent.click(within(cropDialog).getByRole('button', { name: 'Save and use' }));
        });
        await waitFor(() => {
            expect(onChange).toHaveBeenCalledWith(['images/a.png', 'images/b-1080x1350.png']);
        });

        fireEvent.click(screen.getByRole('button', { name: /remove a\.png/i }));
        expect(onChange).toHaveBeenCalledWith(['images/b.png']);
    });

    it('closes a dirty 480px Details slideout cleanly after cropping without prompting to discard old asset edits', async () => {
        const asset = makeAsset({ path: 'images/studio-desk.png', filename: 'studio-desk.png' });
        const cropped = makeAsset({
            path: 'images/studio-desk-1080x1350.png',
            filename: 'studio-desk-1080x1350.png',
            width: 1080,
            height: 1350,
        });

        globalThis.fetch = vi.fn().mockResolvedValue(
            new Response(
                JSON.stringify({ ok: true, path: cropped.path, asset: cropped, renamed: false }),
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

        render(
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

        // Open 480px Details slideout and make it dirty
        fireEvent.click(screen.getByRole('button', { name: 'studio-desk.png' }));
        const slideout = await screen.findByRole('dialog', { name: 'studio-desk.png' });
        fireEvent.change(within(slideout).getByLabelText(/alt text/i), {
            target: { value: 'Unsaved edit on old asset' },
        });

        // Open Crop from inside the dirty slideout and save
        const cropBtn = within(within(slideout).getByTestId('slideout-preview-actions')).getByRole(
            'button',
            { name: 'Crop' },
        );
        fireEvent.click(cropBtn);
        const cropDialog = await screen.findByTestId('crop-image-dialog');

        await act(async () => {
            fireEvent.click(within(cropDialog).getByRole('button', { name: 'Save and use' }));
        });

        await waitFor(() => {
            expect(onChange).toHaveBeenCalledWith('images/studio-desk-1080x1350.png');
            expect(screen.queryByRole('dialog', { name: 'studio-desk.png' })).toBeNull();
        });
        expect(screen.queryByText(/discard unsaved changes/i)).toBeNull();
    });
});
