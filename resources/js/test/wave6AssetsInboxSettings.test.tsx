/**
 * Vitest unit & component coverage for Wave 6 Assets AI, AI / MCP Inbox, and Settings AI:
 * - `resources/js/components/media/GenerateAltTextDialog.tsx`
 * - `resources/js/components/media/GenerateImageSlideout.tsx`
 * - `resources/js/components/media/AudioTranscriptInspector.tsx`
 * - `resources/js/pages/Assets/Index.tsx` (Wave 6 enabled & disabled AI states + audio inspector)
 * - `resources/js/pages/AiInbox/Index.tsx` (Active workflows, Source filter, Alt text, SEO proposals)
 * - `resources/js/pages/Settings/Ai.tsx` (Policy switches, tier, budget, read-only providers, embeddings)
 */

import * as React from 'react';
import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { AudioTranscriptInspector } from '@/components/media/AudioTranscriptInspector';
import { GenerateAltTextDialog } from '@/components/media/GenerateAltTextDialog';
import { GenerateImageSlideout } from '@/components/media/GenerateImageSlideout';
import {
    SettingsDesktopNavRail,
    SettingsMobileNavBar,
} from '@/components/settings/SettingsNavRail';
import { TooltipProvider } from '@/components/ui/tooltip';
import { resetSaveScopeRegistryForTest } from '@/hooks/useHotkeys';
import type { SettingsAiPayload } from '@/types/ai';
import type { SharedAiConfig, SharedPageProps, SharedSite } from '@/types/inertia';
import type { AssetItemDto, AssetsIndexPayload } from '@/types/media';

const mocks = vi.hoisted(() => ({
    visit: vi.fn(),
    reload: vi.fn(),
    get: vi.fn(),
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
        post: vi.fn(),
        on: vi.fn(() => () => {}),
    },
    usePage: () => ({ props: mockPageProps }),
}));

import AiInboxPage, { type AiInboxPayload } from '@/pages/AiInbox/Index';
import AssetsIndexPage from '@/pages/Assets/Index';
import SettingsAiPage from '@/pages/Settings/Ai';

const SITE_EN: SharedSite = {
    handle: 'default',
    name: 'Fieldnotes Journal',
    locale: 'en',
    urlPrefix: '/',
    domain: 'fieldnotes.dev',
    monogram: 'FJ',
    isDefault: true,
};

function makeAiConfig(enabled: boolean): SharedAiConfig {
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
        dailyTokenUsage: 18400,
        dailyTokenBudget: 100000,
    };
}

function baseSharedProps(aiEnabled = true): SharedPageProps {
    return {
        brand: { name: 'Fieldnotes', accentHex: '#1B1B1F', cpPrefix: '/cp' },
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
            taxonomies: [],
            globals: [],
            navigationsCount: 0,
            assetsCount: 2,
            git: { enabled: false, branch: 'main', ahead: 0, syncedLabel: 'local' },
        },
        sites: [SITE_EN],
        activeSite: SITE_EN,
        flash: {},
        errors: {},
        aiPendingCount: 2,
        ai: makeAiConfig(aiEnabled),
    };
}

function makeRasterAsset(overrides: Partial<AssetItemDto> = {}): AssetItemDto {
    return {
        path: 'stories/morning-light.jpg',
        filename: 'morning-light.jpg',
        folder: 'stories',
        disk: 'public',
        url: '/img/custom/stories/morning-light.jpg',
        thumbUrl: '/img/thumb/stories/morning-light.jpg',
        previewUrl: '/cp/assets/file/stories/morning-light.jpg',
        downloadUrl: '/cp/assets/file/stories/morning-light.jpg?download=1',
        mimeType: 'image/jpeg',
        category: 'image',
        isImage: true,
        isRaster: true,
        isSvg: false,
        size: 180000,
        sizeLabel: '176 KB',
        width: 1600,
        height: 1066,
        dimensions: '1600 × 1066',
        alt: null,
        caption: null,
        credit: null,
        missingAlt: true,
        focalPoint: { x: 50, y: 50 },
        focalPointNormalized: [0.5, 0.5],
        updatedAt: '2026-12-20T10:00:00Z',
        updatedLabel: '1h ago',
        backlinkCount: 1,
        backlinks: [],
        ...overrides,
    };
}

function makeAudioAsset(overrides: Partial<AssetItemDto> = {}): AssetItemDto {
    return {
        path: 'audio/fieldnotes-episode-14-quiet-editorial-tools.mp3',
        filename: 'fieldnotes-episode-14-quiet-editorial-tools.mp3',
        folder: 'audio',
        disk: 'public',
        url: '/cp/assets/file/audio/fieldnotes-episode-14-quiet-editorial-tools.mp3',
        thumbUrl: null,
        previewUrl: null,
        downloadUrl:
            '/cp/assets/file/audio/fieldnotes-episode-14-quiet-editorial-tools.mp3?download=1',
        mimeType: 'audio/mpeg',
        category: 'audio',
        isImage: false,
        isRaster: false,
        isSvg: false,
        size: 4_200_000,
        sizeLabel: '4.0 MB',
        width: null,
        height: null,
        dimensions: null,
        alt: null,
        caption: null,
        credit: null,
        missingAlt: false,
        focalPoint: { x: 50, y: 50 },
        focalPointNormalized: [0.5, 0.5],
        updatedAt: '2026-12-20T11:00:00Z',
        updatedLabel: '30m ago',
        backlinkCount: 0,
        backlinks: [],
        transcript: null,
        transcriptSegments: [],
        ...overrides,
    };
}

function renderWithTooltip(node: React.ReactElement) {
    return render(<TooltipProvider>{node}</TooltipProvider>);
}

beforeEach(() => {
    vi.clearAllMocks();
    resetSaveScopeRegistryForTest();
});

afterEach(() => {
    vi.unstubAllGlobals();
});

// ===========================================================================
// 1. Assets AI components & Assets/Index.tsx
// ===========================================================================

describe('Assets Wave 6 AI components', () => {
    it('stages bulk alt-text proposals and copies MCP prompt in GenerateAltTextDialog', async () => {
        const writeText = vi.fn().mockResolvedValue(undefined);
        Object.defineProperty(navigator, 'clipboard', {
            value: { writeText },
            configurable: true,
        });
        const fetchMock = vi.fn().mockResolvedValue({
            ok: true,
            status: 200,
            json: async () => ({
                ok: true,
                stagedCount: 3,
                inboxUrl: '/cp/ai-inbox?tab=alt-text',
                message: 'Staged 3 alt-text proposals.',
            }),
        });
        vi.stubGlobal('fetch', fetchMock);

        const onStaged = vi.fn();
        const onOpenChange = vi.fn();
        render(
            <GenerateAltTextDialog
                open
                onOpenChange={onOpenChange}
                cpPrefix="/cp"
                folder="stories"
                missingAltCount={3}
                selectedAsset={makeRasterAsset()}
                sites={[SITE_EN]}
                modelTier="cheapest"
                onStaged={onStaged}
            />,
        );

        fireEvent.click(screen.getByTestId('copy-mcp-alt-prompt-btn'));
        await waitFor(() => expect(writeText).toHaveBeenCalled());

        fireEvent.click(screen.getByTestId('start-alt-text-workflow-btn'));
        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledWith(
                '/cp/api/ai/assets/alt-text/bulk',
                expect.objectContaining({ method: 'POST' }),
            );
        });
        expect(onStaged).toHaveBeenCalledWith(3, '/cp/ai-inbox?tab=alt-text');
        expect(onOpenChange).toHaveBeenCalledWith(false);
    });

    it('generates an image preview and saves modified alt/credit in GenerateImageSlideout', async () => {
        const fetchMock = vi.fn(async (url: string) => {
            if (url.endsWith('/api/ai/assets/generate')) {
                return new Response(
                    JSON.stringify({
                        ok: true,
                        path: 'generated/desk-study.png',
                        url: '/cp/assets/file/generated/desk-study.png',
                        mimeType: 'image/png',
                        width: 1536,
                        height: 1024,
                        bytes: 98000,
                        alt: 'Minimal wood desk in soft daylight',
                        credit: 'AI generated',
                    }),
                    { status: 201, headers: { 'Content-Type': 'application/json' } },
                );
            }
            if (url.endsWith('/assets/meta')) {
                return new Response(
                    JSON.stringify({ ok: true, asset: makeRasterAsset(), message: 'Saved.' }),
                    { status: 200, headers: { 'Content-Type': 'application/json' } },
                );
            }
            return new Response(JSON.stringify({ ok: true }), { status: 200 });
        });
        vi.stubGlobal('fetch', fetchMock);

        const onSaved = vi.fn();
        const onClose = vi.fn();
        render(
            <GenerateImageSlideout
                cpPrefix="/cp"
                defaultFolder="generated"
                folders={[]}
                canEditMeta
                onGeneratedSaved={onSaved}
                onClose={onClose}
            />,
        );

        fireEvent.click(screen.getByTestId('aspect-ratio-square'));
        fireEvent.change(screen.getByTestId('gen-image-prompt'), {
            target: { value: 'Minimal architectural study in warm morning light' },
        });
        fireEvent.click(screen.getByTestId('gen-image-submit-btn'));

        expect(await screen.findByTestId('gen-image-preview')).toBeInTheDocument();
        expect(screen.getByText('1536 × 1024')).toBeInTheDocument();

        fireEvent.change(screen.getByTestId('gen-image-alt-input'), {
            target: { value: 'Edited editorial alt text' },
        });
        fireEvent.click(screen.getByTestId('gen-image-save-btn'));

        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledWith(
                '/cp/assets/meta',
                expect.objectContaining({ method: 'PUT' }),
            );
        });
        expect(onSaved).toHaveBeenCalledWith('generated/desk-study.png');
        expect(onClose).toHaveBeenCalled();
    });

    it('transcribes audio with diarized mono timestamps, copies, and saves to metadata', async () => {
        const writeText = vi.fn().mockResolvedValue(undefined);
        Object.defineProperty(navigator, 'clipboard', {
            value: { writeText },
            configurable: true,
        });

        const audioAsset = makeAudioAsset();
        const fetchMock = vi.fn(async (url: string) => {
            if (url.endsWith('/api/ai/assets/transcribe')) {
                return new Response(
                    JSON.stringify({
                        ok: true,
                        path: audioAsset.path,
                        text: 'Welcome back to Fieldnotes.',
                        segments: [
                            {
                                speaker: 'Speaker 1',
                                startSeconds: 0,
                                endSeconds: 12,
                                text: 'Welcome back to Fieldnotes.',
                            },
                            {
                                speaker: 'Speaker 2',
                                startSeconds: 12,
                                endSeconds: 26,
                                text: 'Today we talk about calm publishing tools.',
                            },
                        ],
                        savedToMeta: false,
                    }),
                    { status: 200, headers: { 'Content-Type': 'application/json' } },
                );
            }
            if (url.endsWith('/assets/meta')) {
                return new Response(
                    JSON.stringify({
                        ok: true,
                        asset: { ...audioAsset, transcript: 'Welcome back to Fieldnotes.' },
                        message: 'Updated.',
                    }),
                    { status: 200, headers: { 'Content-Type': 'application/json' } },
                );
            }
            return new Response(JSON.stringify({ ok: true }), { status: 200 });
        });
        vi.stubGlobal('fetch', fetchMock);

        const onAssetUpdated = vi.fn();
        render(
            <AudioTranscriptInspector
                asset={audioAsset}
                cpPrefix="/cp"
                canEdit
                aiTranscriptionEnabled
                onAssetUpdated={onAssetUpdated}
            />,
        );

        fireEvent.click(screen.getByTestId('transcribe-audio-btn'));
        expect(await screen.findByTestId('transcript-segments-list')).toBeInTheDocument();
        expect(screen.getByText('[00:00]')).toBeInTheDocument();
        expect(screen.getByText('[00:12]')).toBeInTheDocument();
        expect(screen.getByText('Speaker 1')).toBeInTheDocument();
        expect(screen.getByText('Speaker 2')).toBeInTheDocument();

        fireEvent.click(screen.getByTestId('copy-transcript-btn'));
        await waitFor(() =>
            expect(writeText).toHaveBeenCalledWith(expect.stringContaining('[00:12] Speaker 2')),
        );

        fireEvent.click(screen.getByTestId('save-transcript-meta-btn'));
        await waitFor(() => expect(onAssetUpdated).toHaveBeenCalled());
    });

    it('hides Assets AI triggers when props.ai.enabled is false and shows audio inspector & inline alt trigger when enabled', async () => {
        const raster = makeRasterAsset();
        const audio = makeAudioAsset();
        const basePayload: AssetsIndexPayload = {
            assets: [raster, audio],
            folders: [],
            filters: { folder: '', q: '', mime: 'all', sort: 'newest', select: null },
            summary: {
                totalFiles: 2,
                totalBytes: 4380000,
                totalSizeLabel: '4.2 MB',
                folderFiles: 2,
                folderBytes: 4380000,
                folderSizeLabel: '4.2 MB',
                missingAltCount: 1,
                diskRootLabel: 'public/assets',
            },
            permissions: { canUpload: true, canEdit: true, canDelete: true, canCreateFolder: true },
            limits: {
                maxUploadBytes: 25_000_000,
                maxUploadLabel: '25 MB',
                maxWidth: 4096,
                maxHeight: 4096,
                maxMegapixels: 16.8,
                allowedMimeTypes: ['image/jpeg', 'image/png', 'audio/mpeg'],
            },
        };

        mockPageProps = { ...baseSharedProps(false), ...basePayload };
        const { unmount } = renderWithTooltip(<AssetsIndexPage />);
        expect(screen.queryByTestId('assets-generate-alt-btn')).not.toBeInTheDocument();
        expect(screen.queryByTestId('assets-generate-image-btn')).not.toBeInTheDocument();
        expect(screen.queryByTestId('inspector-generate-alt-btn')).not.toBeInTheDocument();

        // Zero-API-key fallback exposes the quiet alt-text MCP prompt trigger opening zero-key dialog
        const copyAltTrigger = screen.getByTestId('assets-copy-alt-mcp-prompt-btn');
        expect(copyAltTrigger).toHaveTextContent('Copy alt-text MCP prompt');
        fireEvent.click(copyAltTrigger);
        expect(screen.getByTestId('alt-text-zero-key-notice')).toBeInTheDocument();
        expect(screen.getByTestId('start-alt-text-workflow-btn')).toBeDisabled();
        unmount();

        mockPageProps = { ...baseSharedProps(true), ...basePayload };
        const fetchMock = vi.fn().mockResolvedValue({
            ok: true,
            status: 200,
            json: async () => ({
                ok: true,
                alt: 'Sunlit corridor in Lisbon',
                caption: 'Morning light',
            }),
        });
        vi.stubGlobal('fetch', fetchMock);

        renderWithTooltip(<AssetsIndexPage />);
        expect(screen.getByTestId('assets-generate-alt-btn')).toHaveTextContent(
            'Generate alt text (1)',
        );
        expect(screen.getByTestId('assets-generate-image-btn')).toBeInTheDocument();

        // Opening GenerateAltTextDialog from Assets/Index always shows `Tier: cheapest`
        // matching `AssetAltTextAgent`'s `Model::Cheapest` even when global modelTier is balanced.
        fireEvent.click(screen.getByTestId('assets-generate-alt-btn'));
        expect(screen.getByTestId('generate-alt-text-dialog')).toHaveTextContent('Tier: cheapest');
        fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));

        // Inline alt text generate in right inspector
        fireEvent.click(screen.getByTestId('inspector-generate-alt-btn'));
        await waitFor(() => {
            expect(screen.getByDisplayValue('Sunlit corridor in Lisbon')).toBeInTheDocument();
        });

        // Select audio tile -> switches Details inspector to AudioTranscriptInspector
        fireEvent.click(
            screen.getByRole('button', {
                name: /fieldnotes-ep/i,
            }),
        );
        expect(screen.getByTestId('audio-transcript-inspector')).toBeInTheDocument();
        expect(screen.getByTestId('audio-inspector-filename')).toHaveTextContent(
            'fieldnotes-episode-14-quiet-editorial-tools.mp3',
        );
    });

    it('sends recursive flag for missing scope, omits it for selected scope, uses neutral toast on 0 staged, and renders real modelTier', async () => {
        const fetchMock = vi.fn().mockImplementation(async () =>
            new Response(
                JSON.stringify({
                    ok: true,
                    stagedCount: 0,
                    failedCount: 0,
                    message: 'No eligible raster images missing alt text.',
                }),
                { status: 200, headers: { 'Content-Type': 'application/json' } },
            ),
        );
        vi.stubGlobal('fetch', fetchMock);

        const onOpenChange = vi.fn();
        const { rerender } = render(
            <GenerateAltTextDialog
                open
                onOpenChange={onOpenChange}
                cpPrefix="/cp"
                folder="stories"
                recursive={false}
                missingAltCount={2}
                selectedAsset={makeRasterAsset()}
                sites={[SITE_EN]}
                modelTier="smartest"
            />,
        );

        // Info strip renders the real modelTier and durable 50-image workflow copy
        expect(screen.getByTestId('generate-alt-text-dialog')).toHaveTextContent('Tier: smartest');
        expect(screen.getByTestId('generate-alt-text-dialog')).toHaveTextContent(
            'Up to 50 images per workflow',
        );

        fireEvent.click(screen.getByTestId('start-alt-text-workflow-btn'));
        await waitFor(() => {
            expect(mocks.toast).toHaveBeenCalledWith('No eligible raster images missing alt text.');
            expect(screen.getByTestId('start-alt-text-workflow-btn')).toBeEnabled();
        });

        const missingBody = JSON.parse(String(fetchMock.mock.calls[0]?.[1]?.body ?? '{}'));
        expect(missingBody).toEqual({
            folder: 'stories',
            scope: 'missing',
            paths: [],
            language: 'en',
            recursive: false,
        });
        expect(mocks.toastSuccess).not.toHaveBeenCalled();

        // Switch scope to selected -> description adapts cleanly and recursive must not be sent
        rerender(
            <GenerateAltTextDialog
                open
                onOpenChange={onOpenChange}
                cpPrefix="/cp"
                folder="stories"
                recursive={false}
                missingAltCount={2}
                selectedAsset={makeRasterAsset()}
                sites={[SITE_EN]}
                modelTier="smartest"
            />,
        );
        fireEvent.click(screen.getByLabelText(/Selected assets/i));
        expect(screen.getByTestId('generate-alt-text-dialog')).toHaveTextContent(
            'Generate alt text for the selected image in stories',
        );
        expect(screen.getByTestId('generate-alt-text-dialog')).not.toHaveTextContent(
            "don't have alt text yet",
        );
        fireEvent.click(screen.getByTestId('start-alt-text-workflow-btn'));
        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledTimes(2);
            expect(mocks.toast).toHaveBeenCalledTimes(2);
        });

        const selectedBody = JSON.parse(String(fetchMock.mock.calls[1]?.[1]?.body ?? '{}'));
        expect(selectedBody).toEqual({
            folder: 'stories',
            scope: 'selected',
            paths: ['stories/morning-light.jpg'],
            language: 'en',
        });
        expect(selectedBody).not.toHaveProperty('recursive');
    });

    it('handles durable 202 Accepted workflow dispatch, alreadyRunning deduplication, site-identified MCP prompt copy, and zero-key mode in GenerateAltTextDialog', async () => {
        const writeText = vi.fn().mockResolvedValue(undefined);
        Object.defineProperty(navigator, 'clipboard', {
            value: { writeText },
            configurable: true,
        });

        let callCount = 0;
        const fetchMock = vi.fn(async () => {
            callCount += 1;
            if (callCount === 1) {
                return new Response(
                    JSON.stringify({
                        ok: true,
                        workflowRunId: 'wf_alt_202',
                        alreadyRunning: false,
                        totalCount: 14,
                        status: 'queued',
                        inboxUrl: '/cp/ai-inbox?tab=alt-text',
                        message:
                            'Queued alt-text generation for 14 images. Track progress and approve in AI / MCP Inbox.',
                    }),
                    { status: 202, headers: { 'Content-Type': 'application/json' } },
                );
            }
            return new Response(
                JSON.stringify({
                    ok: true,
                    workflowRunId: 'wf_alt_202',
                    alreadyRunning: true,
                    totalCount: 14,
                    status: 'queued',
                    inboxUrl: '/cp/ai-inbox?tab=alt-text',
                    message: 'A bulk alt-text batch for these 14 images is already running.',
                }),
                { status: 200, headers: { 'Content-Type': 'application/json' } },
            );
        });
        vi.stubGlobal('fetch', fetchMock);

        const onStaged = vi.fn();
        const onOpenChange = vi.fn();
        const { rerender } = render(
            <GenerateAltTextDialog
                open
                onOpenChange={onOpenChange}
                cpPrefix="/cp"
                folder="images/2026"
                missingAltCount={14}
                selectedAsset={makeRasterAsset({ path: 'images/2026/desk.jpg' })}
                sites={[SITE_EN]}
                modelTier="balanced"
                brandName="Fieldnotes Journal"
                siteUrl="https://fieldnotes.dev"
                onStaged={onStaged}
            />,
        );

        // Copy folder MCP prompt names the site and real `generate_alt_text` prompt
        fireEvent.click(screen.getByTestId('copy-mcp-alt-prompt-btn'));
        await waitFor(() => {
            expect(writeText).toHaveBeenCalledWith(
                'On Fieldnotes Journal (https://fieldnotes.dev), run the Stoke MCP prompt `generate_alt_text` with folder="images/2026", locale="en", and save each proposed alt text via `update_asset_meta`.',
            );
        });

        // Start workflow handles 202 Accepted durable response with Inbox toast action
        fireEvent.click(screen.getByTestId('start-alt-text-workflow-btn'));
        await waitFor(() => {
            expect(mocks.toastSuccess).toHaveBeenCalledWith(
                'Queued alt-text generation for 14 images. Track progress and approve in AI / MCP Inbox.',
                expect.objectContaining({
                    action: expect.objectContaining({ label: 'Review in Inbox' }),
                }),
            );
        });
        const queuedCall = mocks.toastSuccess.mock.calls.find(
            ([msg]) => typeof msg === 'string' && msg.includes('Queued alt-text generation'),
        );
        const action = (queuedCall?.[1] as { action?: { onClick: () => void } } | undefined)
            ?.action;
        action?.onClick();
        expect(mocks.visit).toHaveBeenCalledWith('/cp/ai-inbox?tab=alt-text');
        expect(onStaged).toHaveBeenCalledWith(14, '/cp/ai-inbox?tab=alt-text');

        // Deduplicated alreadyRunning response uses neutral toast
        fireEvent.click(screen.getByTestId('start-alt-text-workflow-btn'));
        await waitFor(() => {
            expect(mocks.toast).toHaveBeenCalledWith(
                'A bulk alt-text batch for these 14 images is already running.',
                expect.objectContaining({ action: expect.any(Object) }),
            );
        });

        // Zero-key mode disables Start workflow and promotes Copy MCP prompt as primary action
        rerender(
            <GenerateAltTextDialog
                open
                onOpenChange={onOpenChange}
                cpPrefix="/cp"
                folder="images/2026"
                missingAltCount={14}
                selectedAsset={makeRasterAsset({ path: 'images/2026/desk.jpg' })}
                sites={[SITE_EN]}
                brandName="Fieldnotes Journal"
                siteUrl="https://fieldnotes.dev"
                aiAltTextEnabled={false}
                onStaged={onStaged}
            />,
        );
        expect(screen.getByTestId('alt-text-zero-key-notice')).toHaveTextContent(
            'Settings → AI',
        );
        expect(screen.getByTestId('start-alt-text-workflow-btn')).toBeDisabled();
        fireEvent.click(screen.getByLabelText(/Selected assets/i));
        fireEvent.click(screen.getByTestId('copy-mcp-alt-prompt-btn'));
        await waitFor(() => {
            expect(writeText).toHaveBeenLastCalledWith(
                'On Fieldnotes Journal (https://fieldnotes.dev), inspect the Stoke asset "images/2026/desk.jpg", write concise accessible alt text in locale "en", and save it using the Stoke MCP tool `update_asset_meta` with path="images/2026/desk.jpg".',
            );
        });
    });

    it('falls back to saving plain transcript without segments when PUT /cp/assets/meta returns 422', async () => {
        const audioAsset = makeAudioAsset({
            transcript: 'Full interview transcript.',
            transcriptSegments: [
                {
                    speaker: 'Speaker 1',
                    startSeconds: 0,
                    endSeconds: 10,
                    text: 'Full interview transcript.',
                },
            ],
        });
        let metaCalls = 0;
        const fetchMock = vi.fn(async (url: string, init?: RequestInit) => {
            if (url.endsWith('/assets/meta') && init?.method === 'PUT') {
                metaCalls += 1;
                if (metaCalls === 1) {
                    return new Response(
                        JSON.stringify({
                            ok: false,
                            message:
                                'Combined transcript and diarized segments exceed the sidecar metadata size limit.',
                        }),
                        { status: 422, headers: { 'Content-Type': 'application/json' } },
                    );
                }
                return new Response(
                    JSON.stringify({
                        ok: true,
                        asset: {
                            ...audioAsset,
                            transcript: 'Full interview transcript.',
                            transcriptSegments: [],
                        },
                        message: 'Asset details saved.',
                    }),
                    { status: 200, headers: { 'Content-Type': 'application/json' } },
                );
            }
            return new Response(JSON.stringify({ ok: true }), { status: 200 });
        });
        vi.stubGlobal('fetch', fetchMock);

        const onAssetUpdated = vi.fn();
        render(
            <AudioTranscriptInspector
                asset={audioAsset}
                cpPrefix="/cp"
                canEdit
                aiTranscriptionEnabled
                onAssetUpdated={onAssetUpdated}
            />,
        );

        fireEvent.click(screen.getByTestId('save-transcript-meta-btn'));
        await waitFor(() => expect(onAssetUpdated).toHaveBeenCalledTimes(1));

        expect(metaCalls).toBe(2);
        const firstPayload = JSON.parse(String(fetchMock.mock.calls[0]?.[1]?.body ?? '{}'));
        const retryPayload = JSON.parse(String(fetchMock.mock.calls[1]?.[1]?.body ?? '{}'));
        expect(firstPayload.transcriptSegments).toHaveLength(1);
        expect(retryPayload).toEqual({
            path: audioAsset.path,
            transcript: 'Full interview transcript.',
            transcriptSegments: [],
        });
        expect(mocks.toastWarning).toHaveBeenCalledWith(
            'Saved full transcript text without per-segment timestamps (sidecar metadata limit reached).',
        );
        expect(mocks.toastError).not.toHaveBeenCalled();
    });

    it('syncs generated image to Assets on unmount dismissal and tracks dirty state in GenerateImageSlideout', async () => {
        const fetchMock = vi.fn(async () =>
            new Response(
                JSON.stringify({
                    ok: true,
                    path: 'generated/escape-sync.png',
                    url: '/cp/assets/file/generated/escape-sync.png',
                    mimeType: 'image/png',
                    width: 1024,
                    height: 1024,
                    bytes: 48000,
                    alt: 'Initial generated alt',
                    credit: 'AI generated',
                }),
                { status: 201, headers: { 'Content-Type': 'application/json' } },
            ),
        );
        vi.stubGlobal('fetch', fetchMock);

        const onDirtyChange = vi.fn();
        const onRegisterSaveHandler = vi.fn();
        const onGeneratedSaved = vi.fn();
        const { unmount } = render(
            <GenerateImageSlideout
                cpPrefix="/cp"
                defaultFolder="generated"
                folders={[]}
                canEditMeta
                onDirtyChange={onDirtyChange}
                onRegisterSaveHandler={onRegisterSaveHandler}
                onGeneratedSaved={onGeneratedSaved}
                onClose={vi.fn()}
            />,
        );

        fireEvent.change(screen.getByTestId('gen-image-prompt'), {
            target: { value: 'Calm wooden table by a sunlit window' },
        });
        fireEvent.click(screen.getByTestId('gen-image-submit-btn'));
        expect(await screen.findByTestId('gen-image-preview')).toBeInTheDocument();

        // Save handler registered once a generated result exists
        expect(onRegisterSaveHandler).toHaveBeenCalledWith(expect.any(Function));

        // Editing alt text marks the slideout layer dirty
        fireEvent.change(screen.getByTestId('gen-image-alt-input'), {
            target: { value: 'Edited alt before Escape dismiss' },
        });
        expect(onDirtyChange).toHaveBeenCalledWith(true, 1);

        // Dismissing via Escape/scrim (unmounting without clicking Save) still syncs Assets
        unmount();
        expect(onGeneratedSaved).toHaveBeenCalledTimes(1);
        expect(onGeneratedSaved).toHaveBeenCalledWith('generated/escape-sync.png');
    });
});

// ===========================================================================
// 2. AiInbox/Index.tsx Wave 6 (Workflows, Source filter, Alt text, SEO)
// ===========================================================================

describe('AiInbox/Index.tsx Wave 6 tabs, workflows, and source filter', () => {
    function makeWave6InboxPayload(): AiInboxPayload {
        return {
            activity: [
                {
                    id: 1,
                    source: 'builtin_ai',
                    toolName: 'Bulk alt text',
                    rawAction: 'cp.ai.assets.alt_text_bulk',
                    actorId: 'user:1',
                    actorLabel: 'Theo Brennan',
                    transport: 'laravel_ai',
                    transportBadge: 'Theo Brennan',
                    targetPath: 'stories',
                    summary: 'Staged 2 images',
                    subtitle: 'stories · 2 images',
                    outcome: 'ok',
                    statusKind: 'passed',
                    statusLabel: 'Completed',
                    durationMs: null,
                    model: 'gpt-4o-mini',
                    totalTokens: 4200,
                    usageLabel: 'gpt-4o-mini · 4.2k tokens',
                    createdAt: '2026-12-20T14:00:00Z',
                    createdTimeLabel: '14:00:00',
                    createdDayGroup: 'TODAY · DEC 20',
                    createdRelative: '2m ago',
                    linkedReviewId: null,
                },
                {
                    id: 2,
                    source: 'mcp',
                    toolName: 'upsert_entry',
                    rawAction: 'mcp.tool.upsert_entry',
                    actorId: 'mcp_token:5',
                    actorLabel: 'editorial-bot',
                    transport: 'streamable_http',
                    transportBadge: 'HTTP PAT: editorial-bot',
                    targetPath: 'content/collections/articles/notes.md',
                    summary: 'Held in review',
                    subtitle: 'content/collections/articles/notes.md',
                    outcome: 'ok',
                    statusKind: 'held',
                    statusLabel: 'Held in review',
                    durationMs: 14,
                    model: null,
                    totalTokens: null,
                    usageLabel: null,
                    createdAt: '2026-12-20T13:55:00Z',
                    createdTimeLabel: '13:55:00',
                    createdDayGroup: 'TODAY · DEC 20',
                    createdRelative: '7m ago',
                    linkedReviewId: null,
                },
            ],
            reviews: [],
            workflows: [
                {
                    runId: 'wf_task_1',
                    workflow: 'stoke.ai_editorial_task',
                    kind: 'editorial_task',
                    taskId: '01JTASK1',
                    title: 'Editorial task · Refresh archive SEO',
                    subtitle: 'site: default · awaiting approval',
                    status: 'waiting',
                    awaitingApproval: true,
                    pendingApprovals: [
                        {
                            id: 'wf_call_1',
                            tool: 'upsert_entry_draft',
                            arguments: { title: 'Refreshed archive' },
                            reason: 'Draft-only policy',
                        },
                    ],
                    canApprove: true,
                    canReject: true,
                    canCancel: true,
                    decideUrl: '/cp/api/ai/tasks/01JTASK1/decide',
                    cancelUrl: '/cp/ai/workflows/wf_task_1/cancel',
                    createdRelative: '1m ago',
                },
                {
                    runId: 'wf_done_2',
                    workflow: 'stoke.ai_translate',
                    kind: 'translate',
                    taskId: null,
                    title: 'Translate entry -> fr',
                    subtitle: 'articles · completed',
                    status: 'completed',
                    awaitingApproval: false,
                    pendingApprovals: [],
                    canApprove: false,
                    canReject: false,
                    canCancel: false,
                    decideUrl: null,
                    cancelUrl: '/cp/ai/workflows/wf_done_2/cancel',
                    createdRelative: '10m ago',
                },
            ],
            altTextProposals: [
                {
                    id: 11,
                    path: 'stories/morning-light.jpg',
                    filename: 'morning-light.jpg',
                    thumbUrl: '/img/thumb/stories/morning-light.jpg',
                    dimensions: '1600 × 1066',
                    backlinkCount: 2,
                    proposedAlt: 'Sunlight across a linen table',
                    proposedCaption: null,
                    model: 'gpt-4o-mini',
                    totalTokens: 510,
                    createdRelative: '3m ago',
                    canDecide: true,
                    approveUrl: '/cp/ai/proposals/11/approve',
                    rejectUrl: '/cp/ai/proposals/11/reject',
                },
            ],
            seoProposals: [
                {
                    id: 21,
                    entryId: '01JSEO1',
                    collection: 'articles',
                    collectionTitle: 'Articles',
                    site: 'default',
                    siteDomain: 'fieldnotes.dev',
                    entryTitle: 'Quiet tools for editorial work',
                    entryUri: '/articles/quiet-tools',
                    entryStatus: 'published',
                    missingSummary: 'Missing meta title & description',
                    beforeTitle: null,
                    beforeDescription: null,
                    proposedTitle: 'Quiet Editorial Tools — Fieldnotes',
                    proposedDescription: 'How calm workflows keep writers focused.',
                    proposedExcerpt: null,
                    model: 'gpt-4o-mini',
                    totalTokens: 640,
                    createdRelative: '4m ago',
                    canDecide: true,
                    editUrl: '/cp/collections/articles/entries/01JSEO1',
                    approveUrl: '/cp/ai/proposals/21/approve',
                    rejectUrl: '/cp/ai/proposals/21/reject',
                },
            ],
            summary: {
                totalCallsToday: 2,
                totalCalls: 2,
                mcpCount: 1,
                builtinAiCount: 1,
                heldCount: 0,
                failedCount: 0,
                passedCount: 1,
                altTextProposalsCount: 1,
                seoProposalsCount: 1,
                activeWorkflowsCount: 1,
                draftOnlyPolicy: true,
                canManageTokens: true,
            },
            tokensUrl: '/cp/settings/tokens',
            approveAllAltUrl: '/cp/ai/proposals/approve-all',
        };
    }

    it('approves durable workflow step, filters Activity by source with mono usage, and reviews Alt text & SEO proposals', async () => {
        mockPageProps = { ...baseSharedProps(true), ...makeWave6InboxPayload() };
        const fetchMock = vi.fn().mockResolvedValue({
            ok: true,
            status: 200,
            json: async () => ({ ok: true, message: 'Done.' }),
        });
        vi.stubGlobal('fetch', fetchMock);

        renderWithTooltip(<AiInboxPage />);

        // Active workflows strip + durable approval card
        expect(screen.getByTestId('ai-active-workflows-strip')).toBeInTheDocument();
        fireEvent.click(screen.getByTestId('ai-approval-approve-wf_call_1'));
        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledWith(
                '/cp/api/ai/tasks/01JTASK1/decide',
                expect.objectContaining({ method: 'POST' }),
            );
        });

        // Cancel workflow button
        fireEvent.click(screen.getByTestId('cancel-workflow-wf_task_1'));
        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledWith(
                '/cp/ai/workflows/wf_task_1/cancel',
                expect.objectContaining({ method: 'POST' }),
            );
        });

        // Default tab is alt-text (0 pending reviews, 1 alt proposal) -> edit & approve
        expect(screen.getByTestId('inbox-alt-text-panel')).toBeInTheDocument();
        fireEvent.change(screen.getByTestId('alt-proposal-input-11'), {
            target: { value: 'Edited linen table alt text' },
        });
        fireEvent.click(screen.getByTestId('approve-alt-11'));
        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledWith(
                '/cp/ai/proposals/11/approve',
                expect.objectContaining({ method: 'POST' }),
            );
        });

        // Approve all alt text forwards inline edits in `overrides`
        fireEvent.click(screen.getByTestId('btn-approve-all-alt'));
        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledWith(
                '/cp/ai/proposals/approve-all',
                expect.objectContaining({ method: 'POST' }),
            );
        });
        const approveAllCall = fetchMock.mock.calls.find(([u]) =>
            String(u).endsWith('/ai/proposals/approve-all'),
        );
        const approveAllBody = JSON.parse(String(approveAllCall?.[1]?.body ?? '{}'));
        expect(approveAllBody).toEqual({
            kind: 'alt_text',
            overrides: { '11': 'Edited linen table alt text' },
        });

        // Switch to SEO metadata tab -> verify Search result preview & Apply SEO update
        fireEvent.click(screen.getByTestId('inbox-tab-seo'));
        expect(screen.getByTestId('seo-proposal-detail')).toBeInTheDocument();
        expect(screen.getByText('Published · stays live while in review')).toBeInTheDocument();
        fireEvent.click(screen.getByTestId('btn-apply-seo-proposal'));
        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledWith(
                '/cp/ai/proposals/21/approve',
                expect.objectContaining({ method: 'POST' }),
            );
        });

        // Switch to Activity tab -> filter All | MCP Agents | Built-in AI and verify mono usage
        fireEvent.click(screen.getByTestId('inbox-tab-activity'));
        expect(screen.getByText('gpt-4o-mini · 4.2k tokens')).toBeInTheDocument();
        expect(screen.getByText('14 ms')).toBeInTheDocument();

        fireEvent.click(screen.getByTestId('source-filter-builtin_ai'));
        expect(screen.getByText('Bulk alt text')).toBeInTheDocument();
        expect(screen.queryByText('upsert_entry')).not.toBeInTheDocument();

        fireEvent.click(screen.getByTestId('source-filter-mcp'));
        expect(screen.getByText('upsert_entry')).toBeInTheDocument();
        expect(screen.queryByText('Bulk alt text')).not.toBeInTheDocument();
    });

    it('renders accurate mixed-decision batch label for owners and clean Reject all path for non-owner AI admins', async () => {
        const base = makeWave6InboxPayload();
        const multiPayload: AiInboxPayload = {
            ...base,
            activity: [
                {
                    ...base.activity[1],
                    linkedReviewId: 99,
                },
            ],
            workflows: [
                {
                    runId: 'wf_owner',
                    workflow: 'stoke.ai_editorial_task',
                    kind: 'editorial_task',
                    taskId: '01JOWNER',
                    title: 'Owner multi-call task',
                    subtitle: 'site: default · awaiting approval',
                    status: 'waiting',
                    awaitingApproval: true,
                    pendingApprovals: [
                        {
                            id: 'call_a',
                            tool: 'upsert_entry_draft',
                            arguments: { title: 'Draft A' },
                            reason: 'Draft-only policy',
                        },
                        {
                            id: 'call_b',
                            tool: 'upsert_entry_draft',
                            arguments: { title: 'Draft B' },
                            reason: 'Draft-only policy',
                        },
                    ],
                    canApprove: true,
                    canReject: true,
                    canCancel: true,
                    decideUrl: '/cp/api/ai/tasks/01JOWNER/decide',
                    cancelUrl: '/cp/ai/workflows/wf_owner/cancel',
                    createdRelative: '1m ago',
                },
                {
                    runId: 'wf_admin',
                    workflow: 'stoke.ai_editorial_task',
                    kind: 'editorial_task',
                    taskId: '01JADMIN',
                    title: 'Another editor multi-call task',
                    subtitle: 'site: default · awaiting approval',
                    status: 'waiting',
                    awaitingApproval: true,
                    pendingApprovals: [
                        {
                            id: 'call_c',
                            tool: 'upsert_entry_draft',
                            arguments: { title: 'Draft C' },
                            reason: 'Draft-only policy',
                        },
                        {
                            id: 'call_d',
                            tool: 'upsert_entry_draft',
                            arguments: { title: 'Draft D' },
                            reason: 'Draft-only policy',
                        },
                    ],
                    canApprove: false,
                    canReject: true,
                    canCancel: true,
                    decideUrl: '/cp/api/ai/tasks/01JADMIN/decide',
                    cancelUrl: '/cp/ai/workflows/wf_admin/cancel',
                    createdRelative: '2m ago',
                },
            ],
        };
        mockPageProps = { ...baseSharedProps(true), ...multiPayload };
        const fetchMock = vi.fn().mockImplementation(async () =>
            new Response(JSON.stringify({ ok: true, message: 'Done.' }), {
                status: 200,
                headers: { 'Content-Type': 'application/json' },
            }),
        );
        vi.stubGlobal('fetch', fetchMock);

        renderWithTooltip(<AiInboxPage />);

        // Owner batch bar starts as "Approve all (2)", then switches to mixed-decision label
        const ownerSubmit = screen.getByTestId('workflow-batch-submit-wf_owner');
        expect(ownerSubmit).toHaveTextContent('Approve all (2)');

        fireEvent.click(screen.getByTestId('ai-approval-reject-call_a'));
        expect(ownerSubmit).toHaveTextContent('Submit (1 decided, 1 approve)');

        fireEvent.click(ownerSubmit);
        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledWith(
                '/cp/api/ai/tasks/01JOWNER/decide',
                expect.objectContaining({ method: 'POST' }),
            );
            expect(mocks.reload).toHaveBeenCalledTimes(1);
            expect(screen.getByTestId('workflow-batch-reject-wf_admin')).toBeEnabled();
        });
        const ownerCall = fetchMock.mock.calls.find(([u]) =>
            String(u).endsWith('/tasks/01JOWNER/decide'),
        );
        expect(JSON.parse(String(ownerCall?.[1]?.body ?? '{}'))).toEqual({
            byId: {
                call_a: { action: 'reject' },
                call_b: { action: 'approve' },
            },
        });

        // Non-owner AI admin sees no dead-end staging counter or "Queue reject" label
        expect(screen.queryByTestId('workflow-batch-submit-wf_admin')).not.toBeInTheDocument();
        expect(screen.getByTestId('workflow-batch-bar-wf_admin')).toHaveTextContent(
            '2 pending calls · Only the task owner can approve',
        );
        expect(screen.getByTestId('ai-approval-reject-call_c')).toHaveTextContent('Reject');
        expect(screen.getByTestId('ai-approval-reject-call_c')).not.toHaveTextContent(
            'Queue reject',
        );

        fireEvent.click(screen.getByTestId('workflow-batch-reject-wf_admin'));
        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledWith(
                '/cp/api/ai/tasks/01JADMIN/decide',
                expect.objectContaining({ method: 'POST' }),
            );
            expect(mocks.reload).toHaveBeenCalledTimes(2);
        });
        const adminCall = fetchMock.mock.calls.find(([u]) =>
            String(u).endsWith('/tasks/01JADMIN/decide'),
        );
        expect(JSON.parse(String(adminCall?.[1]?.body ?? '{}'))).toEqual({
            byId: {
                call_c: { action: 'reject' },
                call_d: { action: 'reject' },
            },
        });

        // Clickable desktop activity row keeps native <tr> semantics and uses a nested native <button>
        fireEvent.click(screen.getByTestId('inbox-tab-activity'));
        const activityRow = screen.getByTestId('activity-row-2');
        expect(activityRow.tagName).toBe('TR');
        expect(activityRow).not.toHaveAttribute('role', 'button');
        expect(activityRow).not.toHaveAttribute('tabindex');
        const rowActionButton = within(activityRow).getByRole('button', {
            name: /Review upsert_entry/i,
        });
        expect(rowActionButton.tagName).toBe('BUTTON');
        expect(rowActionButton).toHaveAttribute('type', 'button');
        expect(rowActionButton).toHaveAttribute(
            'aria-label',
            expect.stringContaining('upsert_entry'),
        );

        // Activating the row button switches to Drafts where <li> keeps native semantics with a nested <button>
        fireEvent.click(rowActionButton);
        const listItem = screen.getByTestId('mcp-activity-item-2');
        expect(listItem.tagName).toBe('LI');
        expect(listItem).not.toHaveAttribute('role', 'button');
        expect(listItem).not.toHaveAttribute('tabindex');
        expect(listItem).not.toHaveAttribute('aria-pressed');
        const itemActionButton = within(listItem).getByRole('button', {
            name: /Inspect review for upsert_entry/i,
        });
        expect(itemActionButton.tagName).toBe('BUTTON');
        expect(itemActionButton).toHaveAttribute('type', 'button');
        expect(itemActionButton).toHaveAttribute('aria-pressed', 'false');
    });

    it('renders MCP non-alt metadata badges, allows empty-alt clear/credit approvals omitting alt, and skips non-alt rows in Approve all', async () => {
        const base = makeWave6InboxPayload();
        const mcpPayload: AiInboxPayload = {
            ...base,
            altTextProposals: [
                ...base.altTextProposals!,
                {
                    id: 12,
                    path: 'heroes/editorial.png',
                    filename: 'editorial.png',
                    thumbUrl: '/img/thumb/heroes/editorial.png',
                    dimensions: '1200 × 800',
                    backlinkCount: 1,
                    source: 'mcp',
                    proposedAlt: '',
                    proposedCaption: 'Studio desk view',
                    proposedCredit: 'Photo by Samira',
                    proposedFocalPoint: [0.25, 0.75],
                    clearAlt: true,
                    clearCaption: false,
                    clearCredit: false,
                    hasNonAltPatch: true,
                    model: null,
                    totalTokens: null,
                    createdRelative: '1m ago',
                    canDecide: true,
                    approveUrl: '/cp/ai/proposals/12/approve',
                    rejectUrl: '/cp/ai/proposals/12/reject',
                },
            ],
        };
        mockPageProps = { ...baseSharedProps(true), ...mcpPayload };
        const fetchMock = vi.fn().mockImplementation(async (url: string) => {
            if (url.endsWith('/ai/proposals/approve-all')) {
                return new Response(
                    JSON.stringify({
                        ok: true,
                        approvedCount: 1,
                        failedCount: 0,
                        skippedCount: 1,
                        message:
                            'Approved 1 alt-text proposal (1 skipped for individual review).',
                    }),
                    { status: 200, headers: { 'Content-Type': 'application/json' } },
                );
            }
            return new Response(JSON.stringify({ ok: true, message: 'Applied.' }), {
                status: 200,
                headers: { 'Content-Type': 'application/json' },
            });
        });
        vi.stubGlobal('fetch', fetchMock);

        renderWithTooltip(<AiInboxPage />);

        // MCP proposal renders metadata change summary badges and allows approving with empty alt input
        const changes = screen.getByTestId('alt-proposal-changes-12');
        expect(changes).toHaveTextContent('Clears alt text');
        expect(changes).toHaveTextContent('Caption: Studio desk view');
        expect(changes).toHaveTextContent('Credit: Photo by Samira');
        expect(changes).toHaveTextContent('Focal point: 25%, 75%');

        const approveMcpBtn = screen.getByTestId('approve-alt-12');
        expect(approveMcpBtn).toBeEnabled();
        fireEvent.click(approveMcpBtn);
        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledWith(
                '/cp/ai/proposals/12/approve',
                expect.objectContaining({ method: 'POST' }),
            );
        });
        const mcpApproveCall = fetchMock.mock.calls.find(([u]) =>
            String(u).endsWith('/ai/proposals/12/approve'),
        );
        expect(JSON.parse(String(mcpApproveCall?.[1]?.body ?? '{}'))).toEqual({});

        // Approve all button reflects only eligible alt-only count (1, not 2) and warns about skipped items
        const approveAllBtn = screen.getByTestId('btn-approve-all-alt');
        expect(approveAllBtn).toHaveTextContent('Approve all (1)');
        fireEvent.click(approveAllBtn);
        await waitFor(() => {
            expect(mocks.toastWarning).toHaveBeenCalledWith(
                'Approved 1 alt-text proposal (1 skipped for individual review).',
            );
        });
    });

    it('renders durable bulk_alt_text and bulk_seo progress bars, tabular-nums counts, mono metadata, and Cancel action', async () => {
        const base = makeWave6InboxPayload();
        const batchPayload: AiInboxPayload = {
            ...base,
            workflows: [
                {
                    runId: 'wf_bulk_alt_1',
                    workflow: 'stoke.ai_bulk_alt_text',
                    kind: 'bulk_alt_text',
                    taskId: null,
                    title: 'Bulk alt text · images/2026',
                    subtitle: '8/14 images processed',
                    status: 'running',
                    awaitingApproval: false,
                    pendingApprovals: [],
                    canApprove: false,
                    canReject: false,
                    canCancel: true,
                    decideUrl: null,
                    cancelUrl: '/cp/ai/workflows/wf_bulk_alt_1/cancel',
                    createdRelative: '18s ago',
                    processedItems: 8,
                    totalItems: 14,
                    succeededItems: 8,
                    failedItems: 0,
                    model: 'gpt-4o-mini',
                    totalTokens: 4200,
                },
                {
                    runId: 'wf_bulk_seo_2',
                    workflow: 'stoke.ai_bulk_seo',
                    kind: 'bulk_seo',
                    taskId: null,
                    title: 'Bulk SEO metadata · Articles',
                    subtitle: '12 entries queued',
                    status: 'pending',
                    awaitingApproval: false,
                    pendingApprovals: [],
                    canApprove: false,
                    canReject: false,
                    canCancel: true,
                    decideUrl: null,
                    cancelUrl: '/cp/ai/workflows/wf_bulk_seo_2/cancel',
                    createdRelative: 'just now',
                    processedItems: 0,
                    totalItems: 12,
                    succeededItems: 0,
                    failedItems: 1,
                    model: null,
                    totalTokens: 0,
                },
            ],
        };
        mockPageProps = { ...baseSharedProps(true), ...batchPayload };
        const fetchMock = vi.fn().mockResolvedValue(
            new Response(JSON.stringify({ ok: true, message: 'Workflow cancelled.' }), {
                status: 200,
                headers: { 'Content-Type': 'application/json' },
            }),
        );
        vi.stubGlobal('fetch', fetchMock);

        renderWithTooltip(<AiInboxPage />);

        const altRow = screen.getByTestId('workflow-row-wf_bulk_alt_1');
        expect(altRow).toHaveTextContent('Bulk alt text · images/2026');
        const altBar = screen.getByTestId('workflow-progress-bar-wf_bulk_alt_1');
        expect(altBar).toHaveAttribute('role', 'progressbar');
        expect(altBar).toHaveAttribute('aria-valuenow', '8');
        expect(altBar).toHaveAttribute('aria-valuemax', '14');
        expect(altBar.firstElementChild).toHaveStyle({ width: '57%' });
        expect(altBar.firstElementChild).toHaveClass('bg-ai');
        expect(screen.getByTestId('workflow-progress-count-wf_bulk_alt_1')).toHaveTextContent(
            '8 / 14',
        );
        expect(screen.getByTestId('workflow-progress-meta-wf_bulk_alt_1')).toHaveTextContent(
            'gpt-4o-mini · 4.2k tokens · 18s ago',
        );

        const seoRow = screen.getByTestId('workflow-row-wf_bulk_seo_2');
        expect(seoRow).toHaveTextContent('Bulk SEO metadata · Articles');
        expect(seoRow).toHaveTextContent('Queued');
        expect(screen.getByTestId('workflow-progress-count-wf_bulk_seo_2')).toHaveTextContent(
            '0 / 12',
        );
        expect(screen.getByTestId('workflow-progress-meta-wf_bulk_seo_2')).toHaveTextContent(
            '1 failed · just now',
        );

        fireEvent.click(screen.getByTestId('cancel-workflow-wf_bulk_alt_1'));
        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledWith(
                '/cp/ai/workflows/wf_bulk_alt_1/cancel',
                expect.objectContaining({ method: 'POST' }),
            );
        });
    });

    it('renders failed/budget-exhausted batch workflows with error icon (not green checkmark) and polls every 2.5s for active batches', async () => {
        vi.useFakeTimers();
        try {
            const base = makeWave6InboxPayload();
            const payload: AiInboxPayload = {
                ...base,
                workflows: [
                    {
                        runId: 'wf_running_batch',
                        workflow: 'stoke.ai_bulk_seo',
                        kind: 'bulk_seo',
                        taskId: null,
                        title: 'Bulk SEO metadata · Articles',
                        subtitle: '2/5 entries processed',
                        status: 'running',
                        awaitingApproval: false,
                        pendingApprovals: [],
                        canApprove: false,
                        canReject: false,
                        canCancel: true,
                        decideUrl: null,
                        cancelUrl: '/cp/ai/workflows/wf_running_batch/cancel',
                        createdRelative: '5s ago',
                        processedItems: 2,
                        totalItems: 5,
                        succeededItems: 2,
                        failedItems: 0,
                        model: 'gpt-4o-mini',
                        totalTokens: 900,
                    },
                    {
                        runId: 'wf_failed_batch',
                        workflow: 'stoke.ai_bulk_alt_text',
                        kind: 'bulk_alt_text',
                        taskId: null,
                        title: 'Bulk alt text · heroes',
                        subtitle: '0/3 · daily token budget reached',
                        status: 'failed',
                        awaitingApproval: false,
                        pendingApprovals: [],
                        canApprove: false,
                        canReject: false,
                        canCancel: false,
                        decideUrl: null,
                        cancelUrl: '/cp/ai/workflows/wf_failed_batch/cancel',
                        createdRelative: '1m ago',
                    },
                    {
                        runId: 'wf_ok_batch',
                        workflow: 'stoke.ai_bulk_seo',
                        kind: 'bulk_seo',
                        taskId: null,
                        title: 'Bulk SEO metadata · Guides',
                        subtitle: '3 proposals awaiting approval',
                        status: 'completed',
                        awaitingApproval: false,
                        pendingApprovals: [],
                        canApprove: false,
                        canReject: false,
                        canCancel: false,
                        decideUrl: null,
                        cancelUrl: '/cp/ai/workflows/wf_ok_batch/cancel',
                        createdRelative: '2m ago',
                    },
                ],
            };
            mockPageProps = { ...baseSharedProps(true), ...payload };

            renderWithTooltip(<AiInboxPage />);

            expect(
                screen.getByTestId('workflow-status-failed-wf_failed_batch'),
            ).toBeInTheDocument();
            expect(
                screen.queryByTestId('workflow-status-completed-wf_failed_batch'),
            ).not.toBeInTheDocument();
            expect(
                screen.getByTestId('workflow-status-completed-wf_ok_batch'),
            ).toBeInTheDocument();

            const batchReloadCalls = () =>
                mocks.reload.mock.calls.filter(
                    (call) =>
                        Array.isArray((call[0] as { only?: string[] } | undefined)?.only) &&
                        !(call[0] as { only: string[] }).only.includes('activity'),
                );

            // 2.5s lightweight progress poll fires without requesting heavy `summary`/`activity`/`reviews`
            vi.advanceTimersByTime(2500);
            expect(batchReloadCalls()).toHaveLength(1);
            expect(batchReloadCalls()[0][0]).toEqual({
                only: [
                    'workflows',
                    'altTextProposals',
                    'seoProposals',
                    'aiPendingCount',
                ],
                onFinish: expect.any(Function),
            });

            // Overlapping batch poll ticks are skipped while the prior reload is still in flight.
            vi.advanceTimersByTime(2500);
            expect(batchReloadCalls()).toHaveLength(1);

            // Completing the in-flight reload allows the next tick to fire.
            const firstCallOpts = batchReloadCalls()[0][0] as { onFinish?: () => void };
            firstCallOpts.onFinish?.();
            vi.advanceTimersByTime(2500);
            expect(batchReloadCalls()).toHaveLength(2);
            const secondCallOpts = batchReloadCalls()[1][0] as { onFinish?: () => void };
            secondCallOpts.onFinish?.();

            // Background tabs (`document.visibilityState === 'hidden'`) do not poll; returning
            // to visible triggers an immediate catch-up reload.
            const originalVisibility = Object.getOwnPropertyDescriptor(document, 'visibilityState');
            try {
                Object.defineProperty(document, 'visibilityState', {
                    configurable: true,
                    value: 'hidden',
                });
                vi.advanceTimersByTime(5000);
                expect(batchReloadCalls()).toHaveLength(2);

                Object.defineProperty(document, 'visibilityState', {
                    configurable: true,
                    value: 'visible',
                });
                document.dispatchEvent(new Event('visibilitychange'));
                expect(batchReloadCalls()).toHaveLength(3);
            } finally {
                if (originalVisibility) {
                    Object.defineProperty(document, 'visibilityState', originalVisibility);
                } else {
                    delete (document as unknown as Record<string, unknown>).visibilityState;
                }
            }
        } finally {
            vi.useRealTimers();
        }
    });

    it('enforces hasProposedAlt on MCP proposals combining alt + credit and omits alt override on credit-only approval', async () => {
        const base = makeWave6InboxPayload();
        const payload: AiInboxPayload = {
            ...base,
            reviews: [],
            summary: {
                ...base.summary,
                heldCount: 0,
                altTextProposalsCount: 2,
            },
            altTextProposals: [
                {
                    id: 21,
                    path: 'heroes/both.png',
                    filename: 'both.png',
                    thumbUrl: '/img/thumb/heroes/both.png',
                    dimensions: '1200 × 800',
                    backlinkCount: 1,
                    source: 'mcp',
                    hasProposedAlt: true,
                    proposedAlt: 'Proposed mountain alt',
                    proposedCaption: null,
                    proposedCredit: 'Photo by Samira',
                    proposedFocalPoint: null,
                    clearAlt: false,
                    clearCaption: false,
                    clearCredit: false,
                    hasNonAltPatch: true,
                    model: null,
                    totalTokens: null,
                    createdRelative: '1m ago',
                    canDecide: true,
                    approveUrl: '/cp/ai/proposals/21/approve',
                    rejectUrl: '/cp/ai/proposals/21/reject',
                },
                {
                    id: 22,
                    path: 'heroes/credit-only.png',
                    filename: 'credit-only.png',
                    thumbUrl: '/img/thumb/heroes/credit-only.png',
                    dimensions: '1200 × 800',
                    backlinkCount: 0,
                    source: 'mcp',
                    hasProposedAlt: false,
                    proposedAlt: 'Existing disk alt',
                    proposedCaption: null,
                    proposedCredit: 'Archive Credit',
                    proposedFocalPoint: null,
                    clearAlt: false,
                    clearCaption: false,
                    clearCredit: false,
                    hasNonAltPatch: true,
                    model: null,
                    totalTokens: null,
                    createdRelative: '2m ago',
                    canDecide: true,
                    approveUrl: '/cp/ai/proposals/22/approve',
                    rejectUrl: '/cp/ai/proposals/22/reject',
                },
            ],
        };
        mockPageProps = { ...baseSharedProps(true), ...payload };
        const fetchMock = vi.fn().mockResolvedValue(
            new Response(JSON.stringify({ ok: true, message: 'Saved metadata.' }), {
                status: 200,
                headers: { 'Content-Type': 'application/json' },
            }),
        );
        vi.stubGlobal('fetch', fetchMock);

        renderWithTooltip(<AiInboxPage />);

        // 1. Proposal #21 has `hasProposedAlt: true` + credit: clearing input disables Approve
        //    so UI never submits an invalid `{ alt: "" }` that backend would reject with 422.
        const bothInput = screen.getByTestId('alt-proposal-input-21');
        expect(bothInput).not.toHaveAttribute(
            'placeholder',
            'Leave blank to keep existing alt text',
        );
        fireEvent.change(bothInput, { target: { value: '' } });
        expect(screen.getByTestId('approve-alt-21')).toBeDisabled();

        // 2. Proposal #22 has `hasProposedAlt: false` (prefilled with existing disk alt):
        //    approving without editing sends `{}` (no `alt` override), preserving existing disk alt.
        const creditOnlyInput = screen.getByTestId('alt-proposal-input-22');
        expect(creditOnlyInput).toHaveAttribute(
            'placeholder',
            'Leave blank to keep existing alt text',
        );
        fireEvent.click(screen.getByTestId('approve-alt-22'));
        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledWith(
                '/cp/ai/proposals/22/approve',
                expect.objectContaining({
                    method: 'POST',
                    body: JSON.stringify({}),
                }),
            );
        });
    });
});

// ===========================================================================
// 3. Settings/Ai.tsx (Policy switches, budget, secret-free providers, reindex)
// ===========================================================================

describe('Settings/Ai.tsx', () => {
    const sampleSettingsAi: SettingsAiPayload = {
        aiSettings: {
            enabled: true,
            draftOnlyPolicy: true,
            modelTier: 'balanced',
            dailyTokenUsage: 24500,
            dailyTokenBudget: 100000,
            providers: [
                {
                    capability: 'text',
                    label: 'Text',
                    providerChain: 'laravel-cloud → anthropic',
                    configured: true,
                    policyEnabled: true,
                },
                {
                    capability: 'images',
                    label: 'Images',
                    providerChain: 'openai',
                    configured: false,
                    policyEnabled: false,
                },
            ],
        },
        semanticSearch: {
            enabled: true,
            backendLabel: 'SQLite cosine',
            indexedEntries: 12,
            totalEntries: 14,
            lastSyncedLabel: 'synced 5m ago',
        },
        lastSaved: {
            dateLabel: 'Dec 20',
            relativeLabel: '10m ago',
            actor: 'Theo Brennan',
            commitHash: 'a3f9c21',
        },
        configPath: 'config/stoke.yaml',
        saveUrl: '/cp/settings/ai',
        reindexEmbeddingsUrl: '/cp/settings/reindex',
        settingsUrl: '/cp/settings',
        tokensUrl: '/cp/settings/tokens',
    };

    it('renders secret-free provider table, budget bar, policy switches, saves updates, and triggers semantic reindex', async () => {
        mockPageProps = { ...baseSharedProps(true), ...sampleSettingsAi };
        const fetchMock = vi.fn(async (url: string, _init?: RequestInit) => {
            if (url.endsWith('/settings/ai')) {
                return new Response(
                    JSON.stringify({ ok: true, message: 'AI settings saved and reloaded.' }),
                    { status: 200, headers: { 'Content-Type': 'application/json' } },
                );
            }
            if (url.endsWith('/settings/reindex')) {
                return new Response(
                    JSON.stringify({
                        ok: true,
                        indexedEntries: 14,
                        totalEntries: 14,
                        backendLabel: 'SQLite cosine',
                        lastSyncedLabel: 'synced just now',
                        message: 'Reindexed embeddings (2 updated).',
                    }),
                    { status: 200, headers: { 'Content-Type': 'application/json' } },
                );
            }
            return new Response(JSON.stringify({ ok: true }), { status: 200 });
        });
        vi.stubGlobal('fetch', fetchMock);

        const { container } = renderWithTooltip(<SettingsAiPage />);

        // Strict zero-secrets invariant: zero password inputs or API key text inputs
        expect(container.querySelectorAll('input[type="password"]')).toHaveLength(0);
        expect(screen.getByText('laravel-cloud → anthropic')).toBeInTheDocument();
        expect(screen.getByText('Configured')).toBeInTheDocument();
        expect(screen.getByText('Not set')).toBeInTheDocument();
        expect(screen.getByText('24,500 / 100,000 tokens today')).toBeInTheDocument();
        expect(screen.getByTestId('semantic-backend-badge')).toHaveTextContent('SQLite cosine');

        // Reindex embeddings
        fireEvent.click(screen.getByTestId('btn-reindex-embeddings'));
        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledWith(
                '/cp/settings/reindex',
                expect.objectContaining({
                    method: 'POST',
                    body: JSON.stringify({ semantic: true }),
                }),
            );
        });
        expect(await screen.findByText('14 / 14')).toBeInTheDocument();

        // Change model tier & toggle draft-only policy -> Save enabled -> PUT /cp/settings/ai
        expect(screen.getByTestId('settings-ai-save-btn')).toBeDisabled();
        fireEvent.change(screen.getByTestId('select-ai-model-tier'), {
            target: { value: 'smartest' },
        });
        fireEvent.click(screen.getByTestId('switch-ai-draft-only'));
        expect(screen.getByTestId('settings-ai-dirty-indicator')).toBeInTheDocument();

        fireEvent.click(screen.getByTestId('settings-ai-save-btn'));
        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledWith(
                '/cp/settings/ai',
                expect.objectContaining({ method: 'PUT' }),
            );
        });
        const putCall = fetchMock.mock.calls.find(([u]) => String(u).endsWith('/settings/ai'));
        const putBody = JSON.parse(String(putCall?.[1]?.body ?? '{}'));
        expect(putBody).toEqual({
            draftOnlyPolicy: false,
            modelTier: 'smartest',
        });
    });

    it('disables Reindex embeddings while form has unsaved edits and renders non-modelTier field errors', async () => {
        mockPageProps = { ...baseSharedProps(true), ...sampleSettingsAi };
        const fetchMock = vi.fn(async () =>
            new Response(
                JSON.stringify({
                    ok: false,
                    message: 'Validation failed.',
                    errors: { enabled: ['Blocked by env override.'] },
                }),
                { status: 422, headers: { 'Content-Type': 'application/json' } },
            ),
        );
        vi.stubGlobal('fetch', fetchMock);

        renderWithTooltip(<SettingsAiPage />);
        expect(screen.getByTestId('btn-reindex-embeddings')).toBeEnabled();

        // Flipping a toggle marks the form dirty and disables Reindex until saved
        fireEvent.click(screen.getByTestId('switch-ai-draft-only'));
        expect(screen.getByTestId('btn-reindex-embeddings')).toBeDisabled();

        fireEvent.click(screen.getByTestId('settings-ai-save-btn'));
        expect(await screen.findByTestId('settings-ai-errors-banner')).toHaveTextContent(
            'Blocked by env override.',
        );
    });

    it('disables alt/credit inputs when canEditMeta is false and keeps AudioTranscriptInspector intact on unrelated prop reload', async () => {
        const fetchMock = vi.fn(async () =>
            new Response(
                JSON.stringify({
                    ok: true,
                    path: 'generated/no-meta.png',
                    url: '/assets/generated/no-meta.png',
                    mimeType: 'image/png',
                    width: 1024,
                    height: 1024,
                    bytes: 42000,
                    alt: 'Default alt',
                    credit: 'AI generated',
                }),
                { status: 201, headers: { 'Content-Type': 'application/json' } },
            ),
        );
        vi.stubGlobal('fetch', fetchMock);

        render(
            <GenerateImageSlideout
                cpPrefix="/cp"
                defaultFolder="generated"
                folders={[]}
                canEditMeta={false}
                onGeneratedSaved={vi.fn()}
                onClose={vi.fn()}
            />,
        );
        fireEvent.change(screen.getByTestId('gen-image-prompt'), {
            target: { value: 'Study still life' },
        });
        fireEvent.click(screen.getByTestId('gen-image-submit-btn'));
        const img = await screen.findByTestId('gen-image-preview');
        // Unservable `/assets/...` URL automatically resolves to `/cp/assets/file/...`
        expect(img).toHaveAttribute('src', '/cp/assets/file/generated/no-meta.png');
        expect(screen.getByTestId('gen-image-alt-input')).toBeDisabled();
        expect(screen.getByTestId('gen-image-credit-input')).toBeDisabled();

        // AudioTranscriptInspector preserves duration on unrelated Inertia prop reload
        const audioAsset = makeAudioAsset();
        const { container, rerender } = render(
            <AudioTranscriptInspector
                asset={audioAsset}
                cpPrefix="/cp"
                canEdit
                aiTranscriptionEnabled
                onAssetUpdated={vi.fn()}
            />,
        );
        const audioEl = container.querySelector('audio') as HTMLAudioElement;
        Object.defineProperty(audioEl, 'duration', { value: 95, configurable: true });
        fireEvent.loadedMetadata(audioEl);
        expect(screen.getByText('01:35')).toBeInTheDocument();

        // Re-render with same asset.path and a brand-new empty transcriptSegments array reference
        rerender(
            <AudioTranscriptInspector
                asset={{ ...audioAsset, transcriptSegments: [] }}
                cpPrefix="/cp"
                canEdit
                aiTranscriptionEnabled
                onAssetUpdated={vi.fn()}
            />,
        );
        expect(screen.getByText('01:35')).toBeInTheDocument();
    });

    it('syncs effective body.ai when envOverrides revert a toggle so Settings/Ai never stays stuck dirty', async () => {
        mockPageProps = { ...baseSharedProps(true), ...sampleSettingsAi };
        const fetchMock = vi.fn(async () =>
            new Response(
                JSON.stringify({
                    ok: true,
                    ai: {
                        enabled: true,
                        draftOnlyPolicy: true,
                        modelTier: 'balanced',
                        embeddingsEnabled: true,
                    },
                    envOverrides: ['STOKE_AI_ENABLED'],
                    message:
                        'Saved to config/stoke.yaml, but environment override(s) remain active: STOKE_AI_ENABLED.',
                }),
                { status: 200, headers: { 'Content-Type': 'application/json' } },
            ),
        );
        vi.stubGlobal('fetch', fetchMock);

        renderWithTooltip(<SettingsAiPage />);
        const enableSwitch = screen.getByTestId('switch-ai-enabled');
        const saveBtn = screen.getByTestId('settings-ai-save-btn');
        const reindexBtn = screen.getByTestId('btn-reindex-embeddings');

        expect(enableSwitch).toHaveAttribute('data-state', 'checked');
        expect(reindexBtn).toBeEnabled();

        // Toggle Enable AI off -> form becomes dirty and Reindex disables
        fireEvent.click(enableSwitch);
        expect(enableSwitch).toHaveAttribute('data-state', 'unchecked');
        expect(screen.getByTestId('settings-ai-dirty-indicator')).toBeInTheDocument();
        expect(saveBtn).toBeEnabled();
        expect(reindexBtn).toBeDisabled();

        // Save -> server responds with env-overridden `body.ai.enabled: true`
        fireEvent.click(saveBtn);
        await waitFor(() => {
            expect(mocks.toastWarning).toHaveBeenCalled();
            expect(reindexBtn).toBeEnabled();
        });

        // Effective state snaps back cleanly so Unsaved clears and Reindex re-enables
        expect(enableSwitch).toHaveAttribute('data-state', 'checked');
        expect(screen.queryByTestId('settings-ai-dirty-indicator')).not.toBeInTheDocument();
        expect(saveBtn).toBeDisabled();
        expect(mocks.reload).toHaveBeenCalled();
    });

    it('keeps MCP tokens as a clickable link in SettingsNavRail when activeKey is mcp on Settings/Index', () => {
        const onSelectIndexTab = vi.fn();
        render(
            <>
                <SettingsDesktopNavRail
                    activeKey="mcp"
                    settingsUrl="/cp/settings"
                    aiSettingsUrl="/cp/settings/ai"
                    tokensUrl="/cp/settings/tokens"
                    onSelectIndexTab={onSelectIndexTab}
                />
                <SettingsMobileNavBar
                    activeKey="mcp"
                    settingsUrl="/cp/settings"
                    aiSettingsUrl="/cp/settings/ai"
                    tokensUrl="/cp/settings/tokens"
                    onSelectIndexTab={onSelectIndexTab}
                />
            </>,
        );

        const mcpLinks = screen.getAllByRole('link', { name: 'MCP tokens' });
        expect(mcpLinks).toHaveLength(2);
        for (const link of mcpLinks) {
            expect(link).toHaveAttribute('href', '/cp/settings/tokens');
        }
    });
});
