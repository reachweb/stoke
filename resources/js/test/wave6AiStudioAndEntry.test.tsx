/**
 * Vitest unit & component coverage for Wave 6 Entry Editor AI & AI Studio Drawer:
 * - `resources/js/lib/aiStream.ts` (SSE parser, progress pills, conversation hydration)
 * - `resources/js/components/studio/EditorialReadinessCard.tsx`
 * - `resources/js/components/studio/LocalizationPanel.tsx` (AI translate trigger)
 * - `resources/js/components/studio/AiStudioDrawer.tsx` (`AiStudioDrawerBody` & `AiApprovalCard`)
 * - `resources/js/pages/Entries/Edit.tsx` (enabled vs disabled AI surfaces, SEO fill, readiness, localize, ⌘J drawer)
 */

import * as React from 'react';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
    AiApprovalCard,
    AiStudioDrawerBody,
} from '@/components/studio/AiStudioDrawer';
import { EditorialReadinessCard } from '@/components/studio/EditorialReadinessCard';
import { LocalizationPanel } from '@/components/studio/LocalizationPanel';
import { TooltipProvider } from '@/components/ui/tooltip';
import { resetSaveScopeRegistryForTest } from '@/hooks/useHotkeys';
import {
    consumeAiSseResponse,
    hydrateConversationTurns,
    summarizeToolOutput,
} from '@/lib/aiStream';
import type { EntryEditorPayload, EntryLocale } from '@/types/blueprint';
import type { SharedAiConfig, SharedPageProps, SharedSite } from '@/types/inertia';

const mocks = vi.hoisted(() => ({
    visit: vi.fn(),
    reload: vi.fn(),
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
        get: vi.fn(),
        post: vi.fn(),
        on: vi.fn(() => () => {}),
    },
    usePage: () => ({ props: mockPageProps }),
}));

import EntriesEditPage from '@/pages/Entries/Edit';

const SITE_EN: SharedSite = {
    handle: 'default',
    name: 'Fieldnotes Journal',
    locale: 'en',
    urlPrefix: '/',
    domain: 'fieldnotes.dev',
    monogram: 'FJ',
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

function makeEnabledAiConfig(overrides: Partial<SharedAiConfig> = {}): SharedAiConfig {
    return {
        enabled: true,
        draftOnlyPolicy: true,
        modelTier: 'balanced',
        capabilities: {
            text: true,
            embeddings: true,
            classification: true,
            images: true,
            audio: true,
            transcription: true,
            altText: true,
        },
        semanticSearchEnabled: true,
        dailyTokenUsage: 12000,
        dailyTokenBudget: 100000,
        ...overrides,
    };
}

function makeDisabledAiConfig(): SharedAiConfig {
    return {
        enabled: false,
        draftOnlyPolicy: true,
        modelTier: 'cheapest',
        capabilities: {
            text: false,
            embeddings: false,
            classification: false,
            images: false,
            audio: false,
            transcription: false,
            altText: false,
        },
        semanticSearchEnabled: false,
        dailyTokenUsage: 0,
        dailyTokenBudget: null,
    };
}

function makeSseResponse(chunks: string[], conversationId?: string): Response {
    const encoder = new TextEncoder();
    const stream = new ReadableStream<Uint8Array>({
        start(controller) {
            for (const c of chunks) {
                controller.enqueue(encoder.encode(c));
            }
            controller.close();
        },
    });
    const headers: Record<string, string> = { 'Content-Type': 'text/event-stream' };
    if (conversationId) headers['X-Ai-Conversation-Id'] = conversationId;
    return new Response(stream, { status: 200, headers });
}

function makeEntryPayload(): EntryEditorPayload {
    return {
        mode: 'edit',
        collection: {
            handle: 'articles',
            title: 'Articles',
            singularTitle: 'Article',
            route: '/articles/{slug}',
            dated: false,
            structured: false,
            sortDir: 'desc',
            contentDir: 'content/collections/articles/',
            createUrl: '/cp/collections/articles/create',
            indexUrl: '/cp/collections/articles',
            bulkUrl: '/cp/collections/articles/bulk',
            blueprints: [{ key: 'article', handle: 'article', title: 'Article' }],
            sites: [
                { handle: 'default', name: 'Fieldnotes Journal', locale: 'en', code: 'EN' },
                { handle: 'fr', name: 'Fieldnotes FR', locale: 'fr', code: 'FR' },
            ],
            permissions: { canCreate: true, canEdit: true, canPublish: true, canDelete: true },
        },
        blueprint: {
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
                        { handle: 'summary', display: 'Summary', type: 'textarea' },
                        {
                            handle: 'tags',
                            display: 'Tags',
                            type: 'terms',
                            config: { taxonomy: 'tags' },
                        },
                    ],
                },
                {
                    key: 'seo',
                    display: 'SEO',
                    placement: 'main',
                    fields: [
                        { handle: 'seo_title', display: 'SEO title', type: 'text' },
                        { handle: 'seo_description', display: 'SEO description', type: 'textarea' },
                    ],
                },
            ],
        },
        jsonSchema: {
            $schema: 'https://json-schema.org/draft/2020-12/schema',
            type: 'object',
            required: ['title'],
            properties: {
                title: { type: 'string', minLength: 1 },
                summary: { type: ['string', 'null'] },
                tags: { type: 'array', items: { type: 'string' } },
                seo_title: { type: ['string', 'null'] },
                seo_description: { type: ['string', 'null'] },
            },
        },
        entry: {
            id: '01JARTICLE0000000000000001',
            collection: 'articles',
            blueprint: 'article',
            site: 'default',
            slug: 'quiet-tools',
            uri: '/articles/quiet-tools',
            status: 'draft',
            publishedAt: null,
            updatedLabel: '2m ago',
            sourcePath: 'content/collections/articles/quiet-tools.md',
            etag: 'etag-1',
            data: {
                title: 'Quiet tools for editorial work',
                summary: 'Notes on calm interfaces.',
                seo_title: '',
                seo_description: '',
                tags: ['design'],
            },
            bodyMarkdown: 'Body copy about calm editorial workflows.',
            backlinks: [],
        },
        locales: [
            {
                site: 'default',
                name: 'Fieldnotes Journal',
                locale: 'en',
                code: 'EN',
                isOrigin: true,
                isCurrent: true,
                entryId: '01JARTICLE0000000000000001',
                status: 'draft',
                editUrl: '/cp/collections/articles/entries/01JARTICLE0000000000000001',
            },
            {
                site: 'fr',
                name: 'Fieldnotes FR',
                locale: 'fr',
                code: 'FR',
                isOrigin: false,
                isCurrent: false,
                entryId: null,
                status: null,
                editUrl: null,
            },
        ],
        hydratedRelations: {
            entries: {},
            terms: {
                design: {
                    id: 'design',
                    slug: 'design',
                    title: 'Design',
                    taxonomy: 'tags',
                    taxonomyTitle: 'Tags',
                    entryCount: 1,
                },
                guide: {
                    id: 'guide',
                    slug: 'guide',
                    title: 'Guide',
                    taxonomy: 'tags',
                    taxonomyTitle: 'Tags',
                    entryCount: 0,
                },
            },
            assets: {},
        },
        colorPresets: [],
        submitUrl: '/cp/collections/articles/entries/01JARTICLE0000000000000001',
        deleteUrl: '/cp/collections/articles/entries/01JARTICLE0000000000000001',
        revisionCount: 1,
    };
}

function renderWithTooltip(node: React.ReactElement) {
    return render(<TooltipProvider>{node}</TooltipProvider>);
}

beforeEach(() => {
    vi.clearAllMocks();
    resetSaveScopeRegistryForTest();
    Element.prototype.scrollIntoView = vi.fn();
});

afterEach(() => {
    vi.unstubAllGlobals();
});

// ===========================================================================
// 1. aiStream.ts unit tests
// ===========================================================================

describe('aiStream.ts SSE parser & conversation hydration', () => {
    it('parses chunked SSE events including preliminary progress, tool results, approval requests, and end', async () => {
        const resp = makeSseResponse([
            'event: stream_start\ndata: {"type":"stream_start","invocation_id":"inv_1","provider":"openai","model":"gpt-4o-mini"}\n\n',
            'event: tool_call\ndata: {"type":"tool_call","id":"call_1","name":"search_content","arguments":{"q":"guide"}}\r\n\r\n',
            'event: tool_result\ndata: {"type":"tool_result","preliminary":true,"result":{"id":"call_1","name":"search_content","output":{"kind":"text","value":"Scanning 12 entries…"}}}\n\n',
            'event: tool_result\ndata: {"type":"tool_result","preliminary":false,"result":{"id":"call_1","name":"search_content","output":{"kind":"json","value":{"hits":[1,2,3]}}}}\n\n',
            'event: text_delta\ndata: {"type":"text_delta","delta":"Found "}\n\n',
            'event: text_delta\ndata: {"type":"text_delta","delta":"3 entries."}\n\n',
            'event: tool_approval_request\ndata: {"type":"tool_approval_request","pending_approvals":[{"id":"call_2","tool":"upsert_entry_draft","arguments":{"title":"Updated"},"reason":"Draft-only policy"}]}\n\n',
            'event: stream_end\ndata: {"type":"stream_end","text":"Found 3 entries."}\n\n',
        ]);

        const onStreamStart = vi.fn();
        const onTextDelta = vi.fn();
        const onToolCall = vi.fn();
        const onToolResult = vi.fn();
        const onApprovalRequest = vi.fn();
        const onFinished = vi.fn();

        await consumeAiSseResponse(resp, {
            onStreamStart,
            onTextDelta,
            onToolCall,
            onToolResult,
            onApprovalRequest,
            onFinished,
        });

        expect(onStreamStart).toHaveBeenCalledWith({
            invocationId: 'inv_1',
            provider: 'openai',
            model: 'gpt-4o-mini',
        });
        expect(onToolCall).toHaveBeenCalledWith({
            id: 'call_1',
            name: 'search_content',
            arguments: { q: 'guide' },
        });
        expect(onToolResult).toHaveBeenNthCalledWith(1, {
            id: 'call_1',
            name: 'search_content',
            summary: 'Scanning 12 entries…',
            preliminary: true,
            failed: false,
            denied: false,
        });
        expect(onToolResult).toHaveBeenNthCalledWith(2, {
            id: 'call_1',
            name: 'search_content',
            summary: '3 related entries',
            preliminary: false,
            failed: false,
            denied: false,
        });
        expect(onTextDelta).toHaveBeenCalledTimes(2);
        expect(onApprovalRequest).toHaveBeenCalledWith([
            {
                id: 'call_2',
                tool: 'upsert_entry_draft',
                arguments: { title: 'Updated' },
                reason: 'Draft-only policy',
            },
        ]);
        expect(onFinished).toHaveBeenCalledWith(
            expect.objectContaining({ text: 'Found 3 entries.' }),
        );
    });

    it('summarizes various tool outputs cleanly', () => {
        expect(summarizeToolOutput('upsert_entry_draft', { kind: 'text', value: 'x' }, false, true)).toBe(
            'rejected',
        );
        expect(summarizeToolOutput('upsert_entry_draft', { kind: 'text', value: 'x' }, true, false)).toBe(
            'failed',
        );
        expect(summarizeToolOutput('check_broken_links', { kind: 'json', value: { broken_count: 2 } })).toBe(
            '2 broken',
        );
        expect(summarizeToolOutput('validate_project', { kind: 'json', value: { error_count: 0 } })).toBe(
            '0 errors',
        );
        expect(summarizeToolOutput('search_content', { kind: 'json', value: { total: 1 } })).toBe(
            '1 related entry',
        );
        expect(summarizeToolOutput('list_collections', { kind: 'json', value: { collections: [1, 2] } })).toBe(
            '2 collections',
        );
        expect(summarizeToolOutput('query_entries', { kind: 'json', value: { entries: [1] } })).toBe(
            '1 entry',
        );
        expect(summarizeToolOutput('list_assets', { kind: 'json', value: { assets: [1, 2] } })).toBe(
            '2 assets',
        );
        expect(summarizeToolOutput('custom', { kind: 'json', value: { message: 'All set' } })).toBe(
            'All set',
        );
        expect(summarizeToolOutput('custom', { kind: 'json', value: { count: 4 } })).toBe('4 items');
        expect(summarizeToolOutput('custom', { kind: 'json', value: { status: 'queued' } })).toBe(
            'queued',
        );
        expect(summarizeToolOutput('custom', { kind: 'text', value: '{"count":1}' })).toBe('1 item');
        expect(summarizeToolOutput('custom', undefined)).toBe('done');
    });

    it('hydrates stored conversation messages with tool pills', () => {
        const turns = hydrateConversationTurns([
            {
                id: 1,
                agent: 'StokeEditorialAgent',
                role: 'user',
                status: 'complete',
                content: 'Check links',
                createdAt: '2026-12-20T10:00:00Z',
            },
            {
                id: 2,
                agent: 'StokeEditorialAgent',
                role: 'assistant',
                status: 'complete',
                content: 'All links valid.',
                payload: {
                    role: 'assistant',
                    content: [
                        { type: 'tool_call', id: 'c1', name: 'check_broken_links' },
                        { type: 'text', text: 'All links valid.' },
                    ],
                },
                createdAt: '2026-12-20T10:00:02Z',
            },
            {
                id: 3,
                agent: 'StokeEditorialAgent',
                role: 'tool',
                status: 'complete',
                content: '',
                payload: {
                    role: 'tool',
                    content: [
                        {
                            type: 'tool_result',
                            id: 'c1',
                            name: 'check_broken_links',
                            output: { kind: 'json', value: { broken_count: 0 } },
                            failed: false,
                        },
                    ],
                },
                createdAt: '2026-12-20T10:00:03Z',
            },
        ]);

        expect(turns).toHaveLength(2);
        expect(turns[0].role).toBe('user');
        expect(turns[1].role).toBe('assistant');
        expect(turns[1].text).toBe('All links valid.');
        expect(turns[1].tools).toHaveLength(1);
        expect(turns[1].tools[0].status).toBe('done');
        expect(turns[1].tools[0].summary).toBe('0 broken');
    });
});

// ===========================================================================
// 2. EditorialReadinessCard.tsx & LocalizationPanel.tsx
// ===========================================================================

describe('EditorialReadinessCard & LocalizationPanel AI triggers', () => {
    it('renders readiness scores, placeholder warning, filters already-assigned tags, and adds suggested tags', () => {
        const onCheck = vi.fn();
        const onAddSuggestedTerm = vi.fn();
        const { rerender } = render(
            <EditorialReadinessCard
                readiness={null}
                taxonomies={[]}
                assignedTermValues={new Set(['design'])}
                onCheck={onCheck}
                onAddSuggestedTerm={onAddSuggestedTerm}
            />,
        );

        fireEvent.click(screen.getByTestId('editorial-readiness-check-btn'));
        expect(onCheck).toHaveBeenCalledTimes(1);

        rerender(
            <EditorialReadinessCard
                readiness={{
                    has_placeholders: true,
                    matches_tone: true,
                    clarity: {
                        score: 3,
                        confidence: 0.91,
                        probabilities: [0.02, 0.05, 0.13, 0.8],
                        legend: ['Unclear', 'Fair', 'Good', 'Clear'],
                    },
                    seo_readiness: {
                        score: 1,
                        confidence: 0.85,
                        probabilities: [0.1, 0.7, 0.15, 0.05],
                        legend: ['Poor', 'Needs work', 'Good', 'Ready'],
                    },
                }}
                taxonomies={[
                    {
                        taxonomy: 'tags',
                        taxonomyTitle: 'Tags',
                        threshold: 0.65,
                        totalTerms: 2,
                        truncated: false,
                        suggestions: [
                            {
                                slug: 'design',
                                title: 'Design',
                                termId: 'design',
                                probability: 0.96,
                                confidence: 0.94,
                            },
                            {
                                slug: 'guide',
                                title: 'Guide',
                                termId: 'guide',
                                probability: 0.88,
                                confidence: 0.88,
                            },
                        ],
                    },
                ]}
                assignedTermValues={new Set(['design'])}
                onCheck={onCheck}
                onAddSuggestedTerm={onAddSuggestedTerm}
            />,
        );

        expect(screen.getByText('100%')).toBeInTheDocument();
        expect(screen.getByText('Clear')).toBeInTheDocument();
        expect(screen.getByText('33%')).toBeInTheDocument();
        expect(screen.getByText('Needs work')).toBeInTheDocument();
        expect(screen.getByText('Detected')).toBeInTheDocument();

        // Already-assigned "design" is filtered out; "guide" pill is clickable with confidence %
        expect(screen.queryByTestId('suggested-tag-design')).not.toBeInTheDocument();
        const guideBtn = screen.getByTestId('suggested-tag-guide');
        expect(guideBtn).toHaveTextContent('guide');
        expect(guideBtn).toHaveTextContent('88%');
        fireEvent.click(guideBtn);
        expect(onAddSuggestedTerm).toHaveBeenCalledWith(
            'tags',
            expect.objectContaining({ slug: 'guide', title: 'Guide' }),
        );

        // Collapsing via the single accessible header toggle hides the scorecard body cleanly
        const toggleBtn = screen.getByRole('button', { name: 'Editorial readiness' });
        expect(toggleBtn).toHaveAttribute('aria-expanded', 'true');
        fireEvent.click(toggleBtn);
        expect(toggleBtn).toHaveAttribute('aria-expanded', 'false');
        expect(screen.queryByTestId('suggested-tags-list')).not.toBeInTheDocument();
    });

    it('renders Draft missing locales trigger on LocalizationPanel only when AI is enabled', () => {
        const locales: EntryLocale[] = [
            {
                site: 'default',
                name: 'English',
                locale: 'en',
                code: 'EN',
                isOrigin: true,
                isCurrent: true,
                entryId: '01J1',
                status: 'draft',
                editUrl: '/cp/collections/articles/entries/01J1',
            },
            {
                site: 'fr',
                name: 'French',
                locale: 'fr',
                code: 'FR',
                isOrigin: false,
                isCurrent: false,
                entryId: null,
                status: null,
                editUrl: null,
            },
        ];

        const onDraft = vi.fn();
        const { rerender } = render(
            <LocalizationPanel
                locales={locales}
                onLocalizeSite={vi.fn()}
                aiTranslateEnabled={false}
                onDraftMissingLocales={onDraft}
            />,
        );
        expect(screen.queryByTestId('ai-draft-missing-locales-btn')).not.toBeInTheDocument();

        rerender(
            <LocalizationPanel
                locales={locales}
                onLocalizeSite={vi.fn()}
                aiTranslateEnabled
                onDraftMissingLocales={onDraft}
            />,
        );
        const btn = screen.getByTestId('ai-draft-missing-locales-btn');
        expect(btn).toHaveTextContent('Draft missing locales (1)');
        fireEvent.click(btn);
        expect(onDraft).toHaveBeenCalledTimes(1);
    });
});

// ===========================================================================
// 3. AiStudioDrawer.tsx & AiApprovalCard
// ===========================================================================

describe('AiStudioDrawer & AiApprovalCard', () => {
    it('supports Approve, Edit args validation + submission, Reject, and admin-only reject mode', async () => {
        const onDecide = vi.fn();
        const { rerender } = render(
            <AiApprovalCard
                approval={{
                    id: 'call_99',
                    tool: 'upsert_entry_draft',
                    arguments: { title: 'Proposed Title', status: 'in_review' },
                    reason: 'Draft-only policy requires human confirmation.',
                }}
                currentEntryData={{ title: 'Old Title' }}
                onDecide={onDecide}
            />,
        );

        expect(screen.getByText('Approval required')).toBeInTheDocument();
        expect(screen.getByText('upsert_entry_draft')).toBeInTheDocument();

        fireEvent.click(screen.getByTestId('ai-approval-approve-call_99'));
        expect(onDecide).toHaveBeenCalledWith('call_99', { action: 'approve' });

        // Edit args -> invalid JSON shows alert -> valid JSON submits edit
        fireEvent.click(screen.getByTestId('ai-approval-edit-call_99'));
        const textarea = screen.getByTestId('ai-approval-edit-textarea-call_99');
        fireEvent.change(textarea, { target: { value: '{broken json' } });
        fireEvent.click(screen.getByTestId('ai-approval-save-edit-call_99'));
        expect(screen.getByRole('alert')).toBeInTheDocument();

        fireEvent.change(textarea, {
            target: { value: JSON.stringify({ title: 'Edited Title' }) },
        });
        fireEvent.click(screen.getByTestId('ai-approval-save-edit-call_99'));
        expect(onDecide).toHaveBeenCalledWith('call_99', {
            action: 'edit',
            arguments: { title: 'Edited Title' },
        });

        fireEvent.click(screen.getByTestId('ai-approval-reject-call_99'));
        expect(onDecide).toHaveBeenCalledWith('call_99', { action: 'reject' });

        // Admin-only mode (`canApprove={false}`) hides Approve/Edit while keeping Reject
        rerender(
            <AiApprovalCard
                approval={{
                    id: 'call_99',
                    tool: 'upsert_entry_draft',
                    arguments: { title: 'Proposed Title' },
                }}
                canApprove={false}
                onDecide={onDecide}
            />,
        );
        expect(screen.queryByTestId('ai-approval-approve-call_99')).not.toBeInTheDocument();
        expect(screen.queryByTestId('ai-approval-edit-call_99')).not.toBeInTheDocument();
        expect(screen.getByTestId('ai-approval-reject-call_99')).toBeInTheDocument();
    });

    it('streams SSE replies, renders progress pills, and submits approval decisions in AiStudioDrawerBody', async () => {
        const fetchMock = vi.fn(async (url: string) => {
            if (url.includes('/api/ai/conversations?')) {
                return new Response(
                    JSON.stringify({
                        conversations: [
                            {
                                id: 'conv_new',
                                title: 'Tighten the summary',
                                messageCount: 2,
                                awaitingApproval: false,
                                pendingApprovalCount: 0,
                                createdAt: '2026-12-20T09:00:00Z',
                                updatedAt: '2026-12-20T09:05:00Z',
                            },
                        ],
                    }),
                    { status: 200, headers: { 'Content-Type': 'application/json' } },
                );
            }
            if (url.includes('/api/ai/chat')) {
                return makeSseResponse(
                    [
                        'event: stream_start\ndata: {"type":"stream_start","invocation_id":"inv_1"}\n\n',
                        'event: tool_call\ndata: {"type":"tool_call","id":"call_1","name":"get_blueprint"}\n\n',
                        'event: tool_result\ndata: {"type":"tool_result","preliminary":false,"result":{"id":"call_1","name":"get_blueprint","output":{"kind":"text","value":"Loaded article blueprint"}}}\n\n',
                        'event: text_delta\ndata: {"type":"text_delta","delta":"I prepared a summary update."}\n\n',
                        'event: tool_approval_request\ndata: {"type":"tool_approval_request","pending_approvals":[{"id":"call_approve_1","tool":"upsert_entry_draft","arguments":{"summary":"Tighter intro"},"reason":"Draft write"}]}\n\n',
                        'event: stream_end\ndata: {"type":"stream_end","conversation_id":"conv_new"}\n\n',
                    ],
                    'conv_new',
                );
            }
            if (url.includes('/api/ai/conversations/conv_new/approvals')) {
                return makeSseResponse([
                    'event: tool_result\ndata: {"type":"tool_result","preliminary":false,"result":{"id":"call_approve_1","name":"upsert_entry_draft","output":{"kind":"text","value":"Saved"}}}\n\n',
                    'event: text_delta\ndata: {"type":"text_delta","delta":"Saved draft update."}\n\n',
                    'event: stream_end\ndata: {"type":"stream_end","conversation_id":"conv_new"}\n\n',
                ]);
            }
            return new Response(JSON.stringify({ ok: true }), { status: 200 });
        });
        vi.stubGlobal('fetch', fetchMock);

        const onEntryMutated = vi.fn();
        render(
            <AiStudioDrawerBody
                cpPrefix="/cp"
                site="default"
                modelTier="balanced"
                draftOnlyPolicy
                entryContext={{
                    entryId: '01J1',
                    collection: 'articles',
                    collectionTitle: 'Articles',
                    site: 'default',
                    title: 'Quiet tools',
                    slug: 'quiet-tools',
                    currentData: { summary: 'Old summary' },
                }}
                onEntryMutated={onEntryMutated}
                onClose={vi.fn()}
            />,
        );

        const composer = screen.getByTestId('ai-studio-composer-input');
        fireEvent.change(composer, { target: { value: 'Tighten the summary' } });
        fireEvent.click(screen.getByTestId('ai-studio-send-btn'));

        expect(await screen.findByText('I prepared a summary update.')).toBeInTheDocument();
        expect(screen.getByTestId('ai-tool-pill-get_blueprint')).toBeInTheDocument();
        expect(screen.getByTestId('ai-approval-card-call_approve_1')).toBeInTheDocument();

        fireEvent.click(screen.getByTestId('ai-approval-approve-call_approve_1'));
        expect(await screen.findByText('Saved draft update.')).toBeInTheDocument();
        expect(onEntryMutated).toHaveBeenCalled();

        // Clicking + New resets turns cleanly
        fireEvent.click(screen.getByTestId('ai-studio-new-btn'));
        expect(screen.queryByText('Saved draft update.')).not.toBeInTheDocument();
    });
});

// ===========================================================================
// 4. Entries/Edit.tsx Wave 6 integration (disabled vs enabled)
// ===========================================================================

describe('Entries/Edit.tsx Wave 6 AI surfaces', () => {
    function setupSharedProps(ai: SharedAiConfig) {
        const shared: SharedPageProps = {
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
                collections: [{ handle: 'articles', title: 'Articles', entryCount: 1 }],
                taxonomies: [],
                globals: [],
                navigationsCount: 0,
                assetsCount: 0,
                git: { enabled: false, branch: 'main', ahead: 0, syncedLabel: 'local' },
            },
            sites: [SITE_EN, SITE_FR],
            activeSite: SITE_EN,
            flash: {},
            errors: {},
            aiPendingCount: 0,
            ai,
        };
        mockPageProps = shared as unknown as Record<string, unknown>;
    }

    it('hides all Entry Editor AI controls cleanly when props.ai.enabled is false', () => {
        setupSharedProps(makeDisabledAiConfig());
        const payload = makeEntryPayload();
        renderWithTooltip(<EntriesEditPage {...payload} />);

        expect(screen.queryByTestId('entry-ai-studio-trigger')).not.toBeInTheDocument();
        expect(screen.queryByTestId('editorial-readiness-card')).not.toBeInTheDocument();
        expect(screen.queryByTestId('ai-draft-missing-locales-btn')).not.toBeInTheDocument();

        fireEvent.click(screen.getByRole('tab', { name: 'SEO' }));
        expect(screen.queryByTestId('ai-fill-seo-btn')).not.toBeInTheDocument();
    });

    it('wires Fill SEO metadata, Readiness check + auto-tags, Draft missing locales, and ⌘J AI Studio drawer when AI is enabled', async () => {
        setupSharedProps(makeEnabledAiConfig());
        const payload = makeEntryPayload();

        const fetchMock = vi.fn(async (url: string) => {
            if (url.includes('/api/ai/entries/articles/01JARTICLE0000000000000001/seo')) {
                return new Response(
                    JSON.stringify({
                        ok: true,
                        meta: {
                            seo_title: 'Quiet Editorial Tools — Fieldnotes',
                            seo_description:
                                'Why calm interfaces and zero-JS publishing make better articles.',
                            excerpt: 'Calm interfaces.',
                            suggested_keywords: ['editorial'],
                        },
                    }),
                    { status: 200, headers: { 'Content-Type': 'application/json' } },
                );
            }
            if (url.includes('/api/ai/entries/articles/01JARTICLE0000000000000001/classify')) {
                return new Response(
                    JSON.stringify({
                        ok: true,
                        entryId: '01JARTICLE0000000000000001',
                        collection: 'articles',
                        site: 'default',
                        readiness: {
                            has_placeholders: false,
                            matches_tone: true,
                            clarity: {
                                score: 3,
                                confidence: 0.9,
                                probabilities: [0.05, 0.05, 0.1, 0.8],
                                legend: ['Poor', 'Fair', 'Good', 'Strong'],
                            },
                            seo_readiness: {
                                score: 2,
                                confidence: 0.85,
                                probabilities: [0.05, 0.1, 0.7, 0.15],
                                legend: ['Poor', 'Fair', 'Good', 'Strong'],
                            },
                        },
                        taxonomies: [
                            {
                                taxonomy: 'tags',
                                taxonomyTitle: 'Tags',
                                threshold: 0.65,
                                totalTerms: 2,
                                truncated: false,
                                suggestions: [
                                    {
                                        slug: 'guide',
                                        title: 'Guide',
                                        termId: 'guide',
                                        probability: 0.91,
                                        confidence: 0.9,
                                    },
                                ],
                            },
                        ],
                    }),
                    { status: 200, headers: { 'Content-Type': 'application/json' } },
                );
            }
            if (url.includes('/api/ai/entries/articles/01JARTICLE0000000000000001/translate/fr')) {
                return new Response(
                    JSON.stringify({ ok: true, workflowRunId: 'run_1' }),
                    { status: 202, headers: { 'Content-Type': 'application/json' } },
                );
            }
            if (url.includes('/api/ai/conversations')) {
                return new Response(JSON.stringify({ conversations: [] }), {
                    status: 200,
                    headers: { 'Content-Type': 'application/json' },
                });
            }
            return new Response(JSON.stringify({ ok: true }), { status: 200 });
        });
        vi.stubGlobal('fetch', fetchMock);

        renderWithTooltip(<EntriesEditPage {...payload} />);

        // Editorial readiness check & one-click tag pill
        expect(screen.getByTestId('editorial-readiness-card')).toBeInTheDocument();
        fireEvent.click(screen.getByTestId('editorial-readiness-check-btn'));
        expect(await screen.findByText('None detected')).toBeInTheDocument();
        fireEvent.click(screen.getByTestId('suggested-tag-guide'));
        expect(screen.queryByTestId('suggested-tag-guide')).not.toBeInTheDocument();

        // Draft missing locales button
        fireEvent.click(screen.getByTestId('ai-draft-missing-locales-btn'));
        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledWith(
                '/cp/api/ai/entries/articles/01JARTICLE0000000000000001/translate/fr',
                expect.objectContaining({ method: 'POST' }),
            );
        });

        // SEO tab -> Fill SEO metadata
        fireEvent.click(screen.getByRole('tab', { name: 'SEO' }));
        fireEvent.click(screen.getByTestId('ai-fill-seo-btn'));
        await waitFor(() => {
            expect(
                screen.getByDisplayValue('Quiet Editorial Tools — Fieldnotes'),
            ).toBeInTheDocument();
        });

        // Open AI Studio drawer via Meta+J hotkey
        fireEvent.keyDown(window, { key: 'j', metaKey: true });
        expect(await screen.findByTestId('ai-studio-drawer')).toBeInTheDocument();
    });

    it('stages multi-tool-call approvals in AiStudioDrawer and submits all pending IDs together in byId', async () => {
        const sseMultiApproval = [
            'event: tool_approval_request',
            `data: ${JSON.stringify({
                type: 'tool_approval_request',
                pending_approvals: [
                    {
                        id: 'call_a',
                        tool: 'upsert_entry_draft',
                        arguments: { collection: 'articles', slug: 'a', data: { title: 'Title A' } },
                        reason: 'Update entry A',
                    },
                    {
                        id: 'call_b',
                        tool: 'update_asset_meta',
                        arguments: { path: 'stories/a.png', alt: 'Alt A' },
                        reason: 'Update asset alt',
                    },
                ],
            })}`,
            '',
            'event: finished',
            `data: ${JSON.stringify({ type: 'finished', conversation_id: 'conv_multi_1', output: '' })}`,
            '',
            '',
        ].join('\n');

        const sseResumed = [
            'event: text_delta',
            `data: ${JSON.stringify({ type: 'text_delta', delta: 'Applied both updates.' })}`,
            '',
            'event: finished',
            `data: ${JSON.stringify({ type: 'finished', conversation_id: 'conv_multi_1', output: 'Applied both updates.' })}`,
            '',
            '',
        ].join('\n');

        const capturedApprovals: Array<Record<string, unknown>> = [];
        const fetchMock = vi.fn(async (url: string, init?: RequestInit) => {
            if (url.includes('/conversations?')) {
                return new Response(JSON.stringify({ conversations: [] }), {
                    status: 200,
                    headers: { 'Content-Type': 'application/json' },
                });
            }
            if (url.includes('/api/ai/chat')) {
                return new Response(sseMultiApproval, {
                    status: 200,
                    headers: { 'Content-Type': 'text/event-stream' },
                });
            }
            if (url.includes('/conversations/conv_multi_1/approvals')) {
                capturedApprovals.push(
                    JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown>,
                );
                return new Response(sseResumed, {
                    status: 200,
                    headers: { 'Content-Type': 'text/event-stream' },
                });
            }
            return new Response(JSON.stringify({ ok: true }), { status: 200 });
        });
        vi.stubGlobal('fetch', fetchMock);

        render(
            <AiStudioDrawerBody
                cpPrefix="/cp"
                site="default"
                modelTier="balanced"
                draftOnlyPolicy
                onClose={vi.fn()}
            />,
        );

        fireEvent.change(screen.getByTestId('ai-studio-composer-input'), {
            target: { value: 'Update entry and alt text' },
        });
        fireEvent.click(screen.getByTestId('ai-studio-send-btn'));

        expect(await screen.findByTestId('ai-approval-batch-bar')).toBeInTheDocument();
        // Clicking Approve on call_a stages it instead of posting a single-ID 409 request
        fireEvent.click(screen.getByTestId('ai-approval-approve-call_a'));
        expect(screen.getByTestId('ai-approval-staged-call_a')).toHaveTextContent('Will approve');
        expect(capturedApprovals).toHaveLength(0);

        // Clicking Reject on call_b stages it, then Submit all sends BOTH IDs together
        fireEvent.click(screen.getByTestId('ai-approval-reject-call_b'));
        fireEvent.click(screen.getByTestId('ai-approval-batch-submit'));

        await waitFor(() => expect(capturedApprovals).toHaveLength(1));
        expect(capturedApprovals[0]?.byId).toEqual({
            call_a: { action: 'approve' },
            call_b: { action: 'reject' },
        });
        expect(await screen.findByText('Applied both updates.')).toBeInTheDocument();
    });

    it('surfaces mid-stream SSE error events and preserves AiApprovalCard edits across prop object refresh', async () => {
        const sseErrorStream = [
            'event: error',
            `data: ${JSON.stringify({ type: 'error', message: 'Upstream model timed out.' })}`,
            '\r\n\n',
        ].join('\n');

        const fetchMock = vi.fn(async (url: string) => {
            if (url.includes('/conversations?')) {
                return new Response(JSON.stringify({ conversations: [] }), {
                    status: 200,
                    headers: { 'Content-Type': 'application/json' },
                });
            }
            if (url.includes('/api/ai/chat')) {
                return new Response(sseErrorStream, {
                    status: 200,
                    headers: { 'Content-Type': 'text/event-stream' },
                });
            }
            return new Response(JSON.stringify({ ok: true }), { status: 200 });
        });
        vi.stubGlobal('fetch', fetchMock);

        render(
            <AiStudioDrawerBody
                cpPrefix="/cp"
                site="default"
                modelTier="balanced"
                draftOnlyPolicy
                onClose={vi.fn()}
            />,
        );

        fireEvent.change(screen.getByTestId('ai-studio-composer-input'), {
            target: { value: 'Check entry' },
        });
        fireEvent.click(screen.getByTestId('ai-studio-send-btn'));

        expect(await screen.findByRole('alert')).toHaveTextContent('Upstream model timed out.');

        // AiApprovalCard keeps in-progress JSON edits when parent re-renders with fresh arguments ref
        const approvalProps = {
            id: 'call_edit_keep',
            tool: 'upsert_entry_draft',
            arguments: { title: 'Original' },
            reason: 'Edit title',
        };
        const { rerender } = render(
            <AiApprovalCard approval={approvalProps} onDecide={vi.fn()} />,
        );
        fireEvent.click(screen.getByTestId('ai-approval-edit-call_edit_keep'));
        fireEvent.change(screen.getByTestId('ai-approval-edit-textarea-call_edit_keep'), {
            target: { value: '{"title":"User typing"}' },
        });

        // Simulate 4s poll delivering a brand-new `arguments` object reference for the same approval ID
        rerender(
            <AiApprovalCard
                approval={{ ...approvalProps, arguments: { title: 'Original' } }}
                onDecide={vi.fn()}
            />,
        );
        expect(screen.getByTestId('ai-approval-edit-textarea-call_edit_keep')).toHaveValue(
            '{"title":"User typing"}',
        );
    });
});
