import * as React from 'react';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { useForm as useRhfForm } from 'react-hook-form';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { BlueprintForm } from '@/components/fields/BlueprintForm';
import type { FieldRenderContext } from '@/components/fields/types';
import {
    ConflictFieldReviewDrawer,
    ConflictResolutionModal,
    type EntryConflictState,
} from '@/components/studio/ConflictResolutionModal';
import {
    LocalizationPanel,
    TranslationChangesDrawer,
} from '@/components/studio/LocalizationPanel';
import { PresenceAvatarStack, PresenceBanner } from '@/components/studio/PresenceBanner';
import {
    PublishPopover,
    ReviewerActionBar,
    ReviewInspectorCard,
} from '@/components/studio/PublishPopover';
import { SiteSwitcher } from '@/components/studio/SiteSwitcher';
import { TooltipProvider } from '@/components/ui/tooltip';
import { useEntryPresence } from '@/hooks/useEntryPresence';
import {
    configureRealtime,
    resetRealtimeForTests,
    type PresenceMember,
} from '@/lib/echo';
import type {
    EntryEditorPayload,
    EntryFormValues,
    EntryLocale,
    EntryLocalizationMeta,
    ResolvedBlueprintDef,
    ResolvedFieldDef,
} from '@/types/blueprint';
import type { SharedSite } from '@/types/inertia';

// ---------------------------------------------------------------------------
// Inertia & Toast mocks for EntriesEdit + SiteSwitcher tests
// ---------------------------------------------------------------------------

const mockVisit = vi.fn();
const mockPost = vi.fn();
const mockPut = vi.fn();
const mockDelete = vi.fn();
const mockReload = vi.fn();
const mockRouterOn = vi.fn((..._args: unknown[]) => () => {});

vi.mock('@inertiajs/react', () => ({
    Head: ({ title }: { title?: string }) => <title>{title}</title>,
    Link: ({
        href,
        children,
        className,
        preserveScroll,
        ...rest
    }: {
        href: string;
        children: React.ReactNode;
        className?: string;
        preserveScroll?: boolean;
        [key: string]: unknown;
    }) => (
        <a
            href={href}
            className={className}
            data-preserve-scroll={preserveScroll ? 'true' : undefined}
            {...rest}
        >
            {children}
        </a>
    ),
    usePage: () => ({
        props: {
            brand: { name: 'Stoke', accentHex: '', cpPrefix: '/cp', version: '0.1.0' },
            auth: {
                user: {
                    id: 1,
                    name: 'Samira Malik',
                    email: 'sam@fieldnotes.dev',
                    initials: 'SM',
                    isSuperAdmin: true,
                    primaryRole: 'Super Admin',
                    permissions: ['*'],
                },
            },
            sites: [
                {
                    handle: 'en',
                    name: 'Fieldnotes',
                    locale: 'en-US',
                    urlPrefix: '/',
                    domain: 'fieldnotes.dev',
                    monogram: 'FN',
                    isDefault: true,
                },
                {
                    handle: 'fr',
                    name: 'Fieldnotes FR',
                    locale: 'fr-FR',
                    urlPrefix: '/fr',
                    domain: 'fieldnotes.dev',
                    monogram: 'FR',
                    isDefault: false,
                },
            ],
            activeSite: {
                handle: 'en',
                name: 'Fieldnotes',
                locale: 'en-US',
                urlPrefix: '/',
                domain: 'fieldnotes.dev',
                monogram: 'FN',
                isDefault: true,
            },
            nav: {
                collections: [],
                taxonomies: [],
                globals: [],
                navigationsCount: 0,
                assetsCount: 0,
                git: { enabled: false, branch: 'main', ahead: 0, syncedLabel: 'synced' },
            },
            aiPendingCount: 0,
            flash: {},
        },
        flash: {},
    }),
    router: {
        visit: (...args: unknown[]) => mockVisit(...args),
        post: (...args: unknown[]) => mockPost(...args),
        put: (...args: unknown[]) => mockPut(...args),
        delete: (...args: unknown[]) => mockDelete(...args),
        reload: (...args: unknown[]) => mockReload(...args),
        on: (...args: unknown[]) => mockRouterOn(...args),
    },
}));

vi.mock('sonner', () => ({
    toast: Object.assign(vi.fn(), {
        success: vi.fn(),
        error: vi.fn(),
        warning: vi.fn(),
        info: vi.fn(),
    }),
}));

import EntriesEdit from '@/pages/Entries/Edit';

// ---------------------------------------------------------------------------
// Mock Pusher for Presence Hook tests (`useEntryPresence`)
// ---------------------------------------------------------------------------

interface MockPresenceChannel {
    name: string;
    handlers: Map<string, Set<(payload: unknown) => void>>;
    bind: ReturnType<typeof vi.fn>;
    unbind: ReturnType<typeof vi.fn>;
    emit: (event: string, payload: unknown) => void;
}

class MockPresencePusher {
    static instances: MockPresencePusher[] = [];

    readonly subscribed = new Map<string, MockPresenceChannel>();
    readonly connectionListeners = new Map<string, Set<() => void>>();

    connection = {
        state: 'connected',
        socket_id: '98765.43210',
        bind: vi.fn((event: string, cb: () => void) => {
            const set = this.connectionListeners.get(event) ?? new Set();
            set.add(cb);
            this.connectionListeners.set(event, set);
        }),
        unbind: vi.fn((event: string, cb: () => void) => {
            this.connectionListeners.get(event)?.delete(cb);
        }),
    };

    channels = { channels: {} as Record<string, { trigger: ReturnType<typeof vi.fn> }> };

    constructor() {
        MockPresencePusher.instances.push(this);
    }

    subscribe = vi.fn((name: string) => {
        const existing = this.subscribed.get(name);
        if (existing) return existing;
        const handlers = new Map<string, Set<(payload: unknown) => void>>();
        const channel: MockPresenceChannel = {
            name,
            handlers,
            bind: vi.fn((event: string, cb: (payload: unknown) => void) => {
                const set = handlers.get(event) ?? new Set();
                set.add(cb);
                handlers.set(event, set);
            }),
            unbind: vi.fn(),
            emit: (event: string, payload: unknown) => {
                handlers.get(event)?.forEach((cb) => cb(payload));
            },
        };
        this.subscribed.set(name, channel);
        this.channels.channels[name] = { trigger: vi.fn() };
        return channel;
    });

    unsubscribe = vi.fn((name: string) => {
        this.subscribed.delete(name);
        delete this.channels.channels[name];
    });

    disconnect = vi.fn();
}

function PresenceHookHarness({
    collection,
    entryId,
    currentUserId,
}: {
    collection: string;
    entryId: string | null;
    currentUserId: number;
}) {
    const state = useEntryPresence({ collection, entryId, currentUserId, enabled: true });
    return (
        <div>
            <div data-testid="presence-connected">{String(state.isConnected)}</div>
            <div data-testid="presence-status">{state.realtimeStatus}</div>
            <div data-testid="presence-coeditors">
                {state.coEditors.map((m) => `${m.id}:${m.name}:${m.initials}`).join(',')}
            </div>
        </div>
    );
}

const SAMPLE_FIELDS: ResolvedFieldDef[] = [
    { handle: 'title', display: 'Title', type: 'text', required: true, localizable: true },
    { handle: 'subtitle', display: 'Subtitle', type: 'textarea', localizable: true },
    { handle: 'reading_time', display: 'Reading time', type: 'number', localizable: false },
];

const SAMPLE_CONFLICT: EntryConflictState = {
    expected: 'etag-v1',
    actual: 'etag-v2',
    message: 'This entry was modified since you opened it.',
    localValues: {
        slug: 'field-types',
        status: 'in_review',
        publishedAt: null,
        blueprint: 'collections/articles/article',
        site: 'en',
        originId: null,
        data: {
            title: 'Field types we use every day',
            subtitle: 'My updated local subtitle.',
            reading_time: 7,
        },
        bodyMarkdown: 'My revised body paragraph.',
    },
    latest: {
        id: '01JENTRY000000000000000001',
        slug: 'field-types',
        status: 'published',
        publishedAt: null,
        updatedAt: '2026-12-19T10:15:00Z',
        updatedRelative: '12 seconds ago',
        updatedBy: 'Elena Vance',
        etag: 'etag-v2',
        data: {
            title: 'Field types we use every day',
            subtitle: "Elena's saved subtitle from disk.",
            reading_time: 7,
        },
        bodyMarkdown: "Elena's saved body paragraph.",
    },
};

function LocalizedBlueprintHarness({
    localization,
}: {
    localization: NonNullable<FieldRenderContext['localization']>;
}) {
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
                fields: SAMPLE_FIELDS,
            },
        ],
    };

    const form = useRhfForm<EntryFormValues>({
        defaultValues: {
            slug: 'livraison-statique',
            status: 'draft',
            publishedAt: null,
            blueprint: 'collections/articles/article',
            site: 'fr',
            originId: '01JORIGIN',
            data: {
                title: 'Livraison statique Zero-JS',
                subtitle: 'Resume traduit en francais.',
                reading_time: 12,
            },
            bodyMarkdown: '',
        },
    });

    return (
        <BlueprintForm
            blueprint={blueprint}
            form={form}
            context={{
                site: 'fr',
                localization,
            }}
        />
    );
}

beforeEach(() => {
    MockPresencePusher.instances = [];
    resetRealtimeForTests();
    mockVisit.mockReset();
    mockPost.mockReset();
    mockPut.mockReset();
    mockDelete.mockReset();
    mockReload.mockReset();
});

afterEach(() => {
    resetRealtimeForTests();
    vi.restoreAllMocks();
});

// ============================================================================
// 1. T5.3 — Multi-User Entry Presence Hook & UI
// ============================================================================

describe('T5.3 Multi-User Presence (`useEntryPresence`, `PresenceAvatarStack`, `PresenceBanner`)', () => {
    it('degrades silently with zero errors when Reverb is disabled or entryId is null', () => {
        const errorSpy = vi.spyOn(console, 'error').mockImplementation(() => {});
        configureRealtime(null);

        render(<PresenceHookHarness collection="articles" entryId="01JENTRY1" currentUserId={1} />);
        expect(screen.getByTestId('presence-connected')).toHaveTextContent('false');
        expect(screen.getByTestId('presence-status')).toHaveTextContent('disabled');
        expect(screen.getByTestId('presence-coeditors')).toHaveTextContent('');
        expect(errorSpy).not.toHaveBeenCalled();
    });

    it('subscribes to presence channel cp.entry.{collection}.{id}, tracks here/joining/leaving, excludes self, and leaves on unmount', () => {
        configureRealtime(
            {
                enabled: true,
                key: 'stoke-key',
                wsHost: '127.0.0.1',
                wsPort: 8080,
                wssPort: 443,
                wsPath: '',
                forceTls: false,
                authEndpoint: '/broadcasting/auth',
            },
            {
                PusherCtor: MockPresencePusher as unknown as typeof import('pusher-js').default,
            },
        );

        const { unmount } = render(
            <PresenceHookHarness collection="articles" entryId="01JENTRY1" currentUserId={1} />,
        );

        const pusher = MockPresencePusher.instances[0];
        expect(pusher).toBeDefined();
        const channel = pusher.subscribed.get('presence-cp.entry.articles.01JENTRY1');
        expect(channel).toBeDefined();

        // Simulate Pusher presence `subscription_succeeded` (`here`) including self + Elena
        act(() => {
            const membersMap = {
                '1': { id: 1, name: 'Samira Malik', email: 'sam@fieldnotes.dev', initials: 'SM' },
                '2': { id: 2, name: 'Elena Vance', email: 'elena@fieldnotes.dev', initials: 'EV' },
            };
            channel!.emit('pusher:subscription_succeeded', {
                members: membersMap,
                each(cb: (member: { id: string; info: unknown }) => void) {
                    cb({ id: '1', info: membersMap['1'] });
                    cb({ id: '2', info: membersMap['2'] });
                },
            });
        });

        expect(screen.getByTestId('presence-connected')).toHaveTextContent('true');
        expect(screen.getByTestId('presence-coeditors')).toHaveTextContent('2:Elena Vance:EV');

        // Another editor joins (`member_added`)
        act(() => {
            channel!.emit('pusher:member_added', {
                id: '3',
                info: { id: 3, name: 'Hana Mori', email: 'hana@fieldnotes.dev', initials: 'HM' },
            });
        });
        expect(screen.getByTestId('presence-coeditors')).toHaveTextContent(
            '2:Elena Vance:EV,3:Hana Mori:HM',
        );

        // Elena leaves (`member_removed`)
        act(() => {
            channel!.emit('pusher:member_removed', {
                id: '2',
                info: { id: 2, name: 'Elena Vance', email: 'elena@fieldnotes.dev', initials: 'EV' },
            });
        });
        expect(screen.getByTestId('presence-coeditors')).toHaveTextContent('3:Hana Mori:HM');

        unmount();
        expect(pusher.unsubscribe).toHaveBeenCalledWith('presence-cp.entry.articles.01JENTRY1');
    });

    it('renders PresenceAvatarStack (with overflow count) and calm PresenceBanner', () => {
        const coEditors: PresenceMember[] = [
            { id: 2, name: 'Elena Vance', email: 'elena@fieldnotes.dev', initials: 'EV' },
            { id: 3, name: 'Hana Mori', email: 'hana@fieldnotes.dev', initials: 'HM' },
            { id: 4, name: 'Theo Brennan', email: 'theo@fieldnotes.dev', initials: 'TB' },
            { id: 5, name: 'Linnea Holm', email: 'linnea@fieldnotes.dev', initials: 'LH' },
        ];

        render(
            <TooltipProvider>
                <PresenceAvatarStack members={coEditors} maxVisible={3} />
                <PresenceBanner coEditors={coEditors} isConnected />
            </TooltipProvider>,
        );

        expect(screen.getByTestId('presence-avatar-stack')).toHaveTextContent('EV');
        expect(screen.getByTestId('presence-avatar-stack')).toHaveTextContent('+1');
        expect(screen.getByTestId('presence-banner')).toHaveTextContent(
            'Elena Vance and 3 others are also editing this entry — live presence connected',
        );
    });
});

// ============================================================================
// 2. T5.3 — 409 Conflict Modal, Field Review Merge Drawer & EntriesEdit Wiring
// ============================================================================

describe('T5.3 409 Optimistic Concurrency Modal & Field-by-Field Merge Drawer', () => {
    it('renders all 4 conflict options, confirms overwrite explicitly, and requires every differing field to be decided before merging', async () => {
        const onReloadAndReview = vi.fn();
        const onReloadLatest = vi.fn();
        const onViewFieldDiff = vi.fn();
        const onOverwriteWithMine = vi.fn();
        const onSaveMerged = vi.fn();

        const { rerender } = render(
            <ConflictResolutionModal
                open
                conflict={SAMPLE_CONFLICT}
                blueprintFields={SAMPLE_FIELDS}
                onOpenChange={vi.fn()}
                onReloadAndReview={onReloadAndReview}
                onReloadLatest={onReloadLatest}
                onViewFieldDiff={onViewFieldDiff}
                onOverwriteWithMine={onOverwriteWithMine}
            />,
        );

        expect(
            screen.getByText('Entry updated elsewhere (409 Conflict)'),
        ).toBeInTheDocument();
        expect(screen.getByText(/Elena Vance/i)).toBeInTheDocument();

        // Reload & Review (primary Ember action)
        fireEvent.click(screen.getByRole('button', { name: /Reload & Review/i }));
        expect(onReloadAndReview).toHaveBeenCalledTimes(1);

        // Reload Latest
        fireEvent.click(screen.getByRole('button', { name: /Reload Latest/i }));
        expect(onReloadLatest).toHaveBeenCalledTimes(1);

        // View Field Diff
        fireEvent.click(screen.getByRole('button', { name: /View Field Diff/i }));
        expect(onViewFieldDiff).toHaveBeenCalledTimes(1);

        // Overwrite with My Version requires explicit confirmation dialog
        fireEvent.click(screen.getByRole('button', { name: /Overwrite with My Version/i }));
        expect(onOverwriteWithMine).not.toHaveBeenCalled();
        const confirmDialog = await screen.findByTestId('conflict-overwrite-confirm');
        fireEvent.click(
            confirmDialog.querySelector('button[class*="danger"], button:last-of-type')!,
        );
        expect(onOverwriteWithMine).toHaveBeenCalledTimes(1);

        // Now exercise ConflictFieldReviewDrawer (3 differing fields: subtitle, body_markdown, status)
        rerender(
            <ConflictFieldReviewDrawer
                open
                conflict={SAMPLE_CONFLICT}
                blueprintFields={SAMPLE_FIELDS}
                onOpenChange={vi.fn()}
                onSaveMerged={onSaveMerged}
            />,
        );

        const saveBtn = screen.getByRole('button', { name: /Save merged version/i });
        expect(saveBtn).toBeDisabled();
        expect(screen.getByTestId('conflict-decision-progress')).toHaveTextContent(
            '0 of 3 decided',
        );

        // Choose Keep mine on subtitle, Use latest on body_markdown -> still 1 left -> save still disabled!
        fireEvent.click(screen.getByTestId('choose-mine-subtitle'));
        fireEvent.click(screen.getByTestId('choose-latest-body_markdown'));
        expect(screen.getByTestId('conflict-decision-progress')).toHaveTextContent(
            '2 of 3 decided',
        );
        expect(saveBtn).toBeDisabled();

        // Quick-apply "Use latest" for remaining field (`status`) -> now 3 of 3 decided -> save enabled!
        const allUseLatestBtns = screen.getAllByRole('button', { name: /Use latest/i });
        fireEvent.click(allUseLatestBtns[allUseLatestBtns.length - 1]);
        expect(screen.getByTestId('conflict-decision-progress')).toHaveTextContent(
            '3 of 3 decided',
        );
        expect(saveBtn).not.toBeDisabled();

        fireEvent.click(saveBtn);
        expect(onSaveMerged).toHaveBeenCalledTimes(1);
        const [mergedValues, latestEtag] = onSaveMerged.mock.calls[0];
        expect(latestEtag).toBe('etag-v2');
        expect(mergedValues.data.subtitle).toBe('My updated local subtitle.');
        expect(mergedValues.bodyMarkdown).toBe("Elena's saved body paragraph.");
        expect(mergedValues.status).toBe('published');
    });

    it('opens 409 conflict modal from EntriesEdit when router.put receives HTTP 409 etag_mismatch', async () => {
        const editorProps: EntryEditorPayload = {
            mode: 'edit',
            collection: {
                handle: 'articles',
                title: 'Articles',
                singularTitle: 'Article',
                route: '/articles/{slug}',
                dated: false,
                structured: false,
                sortDir: 'desc',
                contentDir: 'content/collections/articles',
                createUrl: '/cp/collections/articles/entries/create',
                indexUrl: '/cp/collections/articles',
                bulkUrl: '/cp/collections/articles/bulk',
                blueprints: [],
                sites: [],
                permissions: { canCreate: true, canEdit: true, canPublish: true, canDelete: true },
            },
            blueprint: {
                key: 'collections/articles/article',
                handle: 'article',
                namespace: 'collections/articles',
                title: 'Article',
                sections: [{ key: 'main', display: 'Content', placement: 'main', fields: SAMPLE_FIELDS }],
            },
            jsonSchema: { type: 'object', properties: { title: { type: 'string' } } },
            entry: {
                id: '01JENTRY000000000000000001',
                collection: 'articles',
                slug: 'field-types',
                status: 'in_review',
                blueprint: 'collections/articles/article',
                site: 'en',
                sourcePath: 'content/collections/articles/field-types.md',
                etag: 'etag-v1',
                data: { title: 'Field types we use every day', subtitle: 'Initial', reading_time: 7 },
                bodyMarkdown: 'Initial body',
                backlinks: [],
            },
            locales: [],
            hydratedRelations: { entries: {}, terms: {}, assets: {} },
            colorPresets: [],
            submitUrl: '/cp/collections/articles/entries/01JENTRY000000000000000001',
        };

        mockPut.mockImplementation((_url: string, _data: unknown, options: {
            headers?: Record<string, string>;
            onHttpException?: (res: { status: number; data: unknown }) => boolean | undefined;
            onFinish?: () => void;
        }) => {
            expect(options.headers?.['If-Match']).toBe('"etag-v1"');
            const handled = options.onHttpException?.({
                status: 409,
                data: {
                    error: 'etag_mismatch',
                    expected: 'etag-v1',
                    actual: 'etag-v2',
                    message: 'Conflict detected.',
                    latest: SAMPLE_CONFLICT.latest,
                },
            });
            expect(handled).toBe(false);
            options.onFinish?.();
        });

        render(
            <TooltipProvider>
                <EntriesEdit {...editorProps} />
            </TooltipProvider>,
        );

        // Submit the form (`Cmd+S` / form submit) -> triggers router.put -> 409 opens ConflictResolutionModal!
        const formEl = document.querySelector('form');
        expect(formEl).not.toBeNull();
        fireEvent.submit(formEl!);

        expect(
            await screen.findByText('Entry updated elsewhere (409 Conflict)'),
        ).toBeInTheDocument();
        expect(screen.getByRole('button', { name: /Reload & Review/i })).toBeInTheDocument();
    });
});

// ============================================================================
// 3. T5.4 — Publish Popover, Reviewer Action Bar & Meta Inspector Review Card
// ============================================================================

describe('T5.4 PublishPopover, ReviewerActionBar & ReviewInspectorCard', () => {
    const reviewers = [
        { id: 10, name: 'Elena Vance', email: 'elena@fieldnotes.dev', initials: 'EV', role: 'Managing Editor' },
        { id: 11, name: 'Theo Brennan', email: 'theo@fieldnotes.dev', initials: 'TB', role: 'Editor' },
    ];

    it('supports all 4 publishing popover modes (publish, schedule, submit-for-review with note, revert-to-draft)', async () => {
        const onPublishNow = vi.fn();
        const onSchedule = vi.fn();
        const onSubmitForReview = vi.fn();
        const onRevertToDraft = vi.fn();

        const { rerender } = render(
            <PublishPopover
                status="draft"
                siteDomain="fieldnotes.dev"
                canPublish
                canEdit
                open
                reviewers={reviewers}
                onPublishNow={onPublishNow}
                onSchedule={onSchedule}
                onSubmitForReview={onSubmitForReview}
                onRevertToDraft={onRevertToDraft}
            />,
        );

        // 1. Publish now
        fireEvent.click(screen.getByTestId('publish-option-publish'));
        fireEvent.click(screen.getByTestId('publish-popover-confirm'));
        expect(onPublishNow).toHaveBeenCalledTimes(1);

        // 2. Schedule for later (future UTC timestamp)
        fireEvent.click(screen.getByTestId('publish-option-schedule'));
        fireEvent.change(screen.getByLabelText('Schedule date (UTC)'), {
            target: { value: '2030-12-24' },
        });
        fireEvent.change(screen.getByLabelText('Schedule time (UTC)'), {
            target: { value: '09:00' },
        });
        fireEvent.click(screen.getByTestId('publish-popover-confirm'));
        expect(onSchedule).toHaveBeenCalledWith('2030-12-24T09:00:00.000Z');

        // 3. Submit for editorial review with one-line note
        fireEvent.click(screen.getByTestId('publish-option-review'));
        fireEvent.click(screen.getByRole('button', { name: /Add a note/i }));
        fireEvent.change(screen.getByPlaceholderText(/one-line note/i), {
            target: { value: 'Ready for Friday morning issue.' },
        });
        fireEvent.click(screen.getByTestId('publish-popover-confirm'));
        expect(onSubmitForReview).toHaveBeenCalledWith({
            reviewerId: 10,
            note: 'Ready for Friday morning issue.',
        });

        // 4. Scheduled entry view: "Change schedule" & "Revert to draft" ("Cancels the schedule")
        rerender(
            <PublishPopover
                status="scheduled"
                siteDomain="fieldnotes.dev"
                canPublish
                canEdit
                open
                activeSchedule={{
                    scheduledAt: '2030-12-24T09:00:00Z',
                    scheduledLabel: 'Dec 24, 09:00 UTC',
                    scheduleNonce: 'nonce-1',
                    workflowRunId: 'wf-1',
                }}
                reviewers={reviewers}
                onPublishNow={onPublishNow}
                onSchedule={onSchedule}
                onSubmitForReview={onSubmitForReview}
                onRevertToDraft={onRevertToDraft}
            />,
        );

        expect(screen.getByText(/Goes live Dec 24, 09:00 UTC/i)).toBeInTheDocument();
        expect(screen.getByText('Change schedule')).toBeInTheDocument();
        expect(screen.getByText('Revert to draft')).toBeInTheDocument();
        expect(screen.getByText('Cancels the schedule')).toBeInTheDocument();

        fireEvent.click(screen.getByTestId('publish-option-draft'));
        fireEvent.click(screen.getByTestId('publish-popover-confirm'));
        expect(onRevertToDraft).toHaveBeenCalledTimes(1);
    });

    it('renders assigned ReviewerActionBar (requiring feedback for Request changes) and ReviewInspectorCard', () => {
        const onApproveAndPublish = vi.fn();
        const onRequestChanges = vi.fn();
        const onViewChanges = vi.fn();

        const review = {
            id: 42,
            status: 'in_review',
            authorId: 2,
            authorName: 'Samira Malik',
            authorInitials: 'SM',
            reviewerId: 1,
            reviewerName: 'Elena Vance',
            note: 'Tightened the intro and added two benchmarks.',
            createdAt: '2026-12-19T08:00:00Z',
            createdRelative: '2 hours ago',
            isCurrentUserReviewer: true,
            canDecide: true,
            sinceLabel: 'since v3',
        };

        render(
            <div>
                <ReviewerActionBar
                    review={review}
                    defaultRequestChangesOpen
                    onApproveAndPublish={onApproveAndPublish}
                    onRequestChanges={onRequestChanges}
                />
                <ReviewInspectorCard review={review} onViewChanges={onViewChanges} />
            </div>,
        );

        // Inspector review card displays requester, note, and View changes
        expect(screen.getByText(/Samira Malik asked for your review/i)).toBeInTheDocument();
        expect(
            screen.getByText(/Tightened the intro and added two benchmarks/i),
        ).toBeInTheDocument();
        fireEvent.click(screen.getByText('View changes'));
        expect(onViewChanges).toHaveBeenCalledTimes(1);

        // Request changes submit button stays disabled until feedback is entered
        const sendBackBtn = screen.getByTestId('reviewer-send-back-confirm');
        expect(sendBackBtn).toBeDisabled();
        fireEvent.change(screen.getByLabelText(/Feedback for Samira/i), {
            target: { value: 'Please double-check the latency benchmark numbers.' },
        });
        expect(sendBackBtn).not.toBeDisabled();
        fireEvent.click(sendBackBtn);
        expect(onRequestChanges).toHaveBeenCalledWith(
            'Please double-check the latency benchmark numbers.',
        );

        // Approve & publish invokes approval handler directly
        fireEvent.click(screen.getByTestId('reviewer-approve-publish'));
        expect(onApproveAndPublish).toHaveBeenCalledTimes(1);
    });
});

// ============================================================================
// 4. T5.8 — Multi-Site Switcher, Localization Panel, Inherited Fields & Review Drawer
// ============================================================================

describe('T5.8 Multi-Site Switcher, LocalizationPanel, Inherited Field Indicators & TranslationChangesDrawer', () => {
    const sites: SharedSite[] = [
        {
            handle: 'en',
            name: 'Fieldnotes',
            locale: 'en-US',
            urlPrefix: '/',
            domain: 'fieldnotes.dev',
            monogram: 'FN',
            isDefault: true,
        },
        {
            handle: 'fr',
            name: 'Fieldnotes FR',
            locale: 'fr-FR',
            urlPrefix: '/fr',
            domain: 'fieldnotes.dev',
            monogram: 'FR',
            isDefault: false,
        },
        {
            handle: 'de',
            name: 'Fieldnotes DE',
            locale: 'de-DE',
            urlPrefix: '/de',
            domain: 'fieldnotes.dev',
            monogram: 'DE',
            isDefault: false,
        },
    ];

    const entryLocales: EntryLocale[] = [
        {
            site: 'en',
            code: 'EN',
            name: 'Fieldnotes',
            locale: 'en-US',
            entryId: '01JORIGIN',
            status: 'published',
            editUrl: '/cp/collections/articles/entries/01JORIGIN',
            isOrigin: true,
            isCurrent: false,
            outdatedCount: 0,
        },
        {
            site: 'fr',
            code: 'FR',
            name: 'Fieldnotes FR',
            locale: 'fr-FR',
            entryId: '01JFR0001',
            status: 'draft',
            editUrl: '/cp/collections/articles/entries/01JFR0001',
            isOrigin: false,
            isCurrent: true,
            outdatedCount: 2,
        },
        {
            site: 'de',
            code: 'DE',
            name: 'Fieldnotes DE',
            locale: 'de-DE',
            entryId: null,
            status: null,
            editUrl: null,
            isOrigin: false,
            isCurrent: false,
            outdatedCount: 0,
        },
    ];

    const localizationMeta: EntryLocalizationMeta = {
        isLocalized: true,
        originEntryId: '01JORIGIN',
        originSite: 'en',
        originCode: 'EN',
        originName: 'Fieldnotes',
        originEditUrl: '/cp/collections/articles/entries/01JORIGIN',
        originUpdatedAt: '2026-12-19T10:00:00Z',
        originUpdatedRelative: '12m ago',
        originUpdatedBy: 'Elena Vance',
        nonLocalizableFields: ['reading_time'],
        outdatedFields: [
            {
                handle: 'title',
                label: 'Title',
                fieldType: 'text',
                originPrevious: 'Zero-JS Static Delivery',
                originCurrent: 'Zero-JS Static Delivery in 2026',
                originUpdatedAt: '2026-12-19T10:00:00Z',
                originUpdatedRelative: '12m ago',
                originUpdatedBy: 'Elena Vance',
            },
            {
                handle: 'subtitle',
                label: 'Subtitle',
                fieldType: 'textarea',
                originPrevious: 'Fast static pages.',
                originCurrent: 'Fast flat-file pages.',
                originUpdatedAt: '2026-12-19T10:00:00Z',
                originUpdatedRelative: '12m ago',
                originUpdatedBy: 'Elena Vance',
            },
        ],
    };

    it('renders SiteSwitcher pill and LocalizationPanel with Translated, Missing (+ Localize), and Outdated vs. Origin states', () => {
        const onLocalizeSite = vi.fn();
        const onOpenReviewChanges = vi.fn();
        const onBeforeNavigateLocale = vi.fn();

        render(
            <div>
                <SiteSwitcher
                    sites={sites}
                    activeSite={sites[1]}
                    entryLocales={entryLocales}
                />
                <LocalizationPanel
                    locales={entryLocales}
                    localization={localizationMeta}
                    canLocalize
                    onLocalizeSite={onLocalizeSite}
                    onBeforeNavigateLocale={onBeforeNavigateLocale}
                    onOpenReviewChanges={onOpenReviewChanges}
                />
            </div>,
        );

        expect(screen.getByTestId('topbar-site-switcher')).toHaveTextContent('FR');
        expect(screen.getByTestId('topbar-site-switcher')).toHaveTextContent('Fieldnotes FR');

        expect(screen.getByText('2 / 3 sites')).toBeInTheDocument();
        expect(screen.getByText('Translated')).toBeInTheDocument();
        expect(screen.getByText('Missing')).toBeInTheDocument();
        expect(screen.getByTestId('localization-outdated-notice')).toHaveTextContent(
            'Outdated vs. Origin · 2 fields',
        );

        // Non-current origin row is a full-row link with preserveScroll and fires onBeforeNavigateLocale on plain clicks only.
        const originRow = screen.getByTestId('localization-row-en');
        expect(originRow.tagName).toBe('A');
        expect(originRow).toHaveAttribute('href', '/cp/collections/articles/entries/01JORIGIN');
        expect(originRow).toHaveAttribute('data-preserve-scroll', 'true');
        fireEvent.click(originRow, { metaKey: true });
        expect(onBeforeNavigateLocale).not.toHaveBeenCalled();
        fireEvent.click(originRow);
        expect(onBeforeNavigateLocale).toHaveBeenCalledWith(entryLocales[0]);

        // Current row is not a link and carries aria-current="page".
        const currentRow = screen.getByTestId('localization-row-fr');
        expect(currentRow.tagName).toBe('DIV');
        expect(currentRow).toHaveAttribute('aria-current', 'page');

        fireEvent.click(screen.getByTestId('localize-btn-de'));
        expect(onLocalizeSite).toHaveBeenCalledWith('de');

        fireEvent.click(screen.getByTestId('review-translation-changes-btn'));
        expect(onOpenReviewChanges).toHaveBeenCalledTimes(1);
    });

    it('renders inherited Synced from EN origin badges (disabled) and Localizable + Outdated pills inside BlueprintForm', () => {
        render(
            <LocalizedBlueprintHarness
                localization={{
                    isLocalized: true,
                    originCode: 'EN',
                    outdatedHandles: new Set(['title']),
                    nonLocalizableHandles: new Set(['reading_time']),
                }}
            />,
        );

        // Non-localizable `reading_time` shows Link2 "Synced from EN origin" badge and is disabled
        expect(screen.getByTestId('field-inherited-badge-reading_time')).toHaveTextContent(
            'Synced from EN origin',
        );
        expect(screen.getByLabelText('Reading time')).toBeDisabled();

        // Outdated localizable `title` shows both Outdated and Localizable badges and stays editable
        expect(screen.getByTestId('field-outdated-badge-title')).toHaveTextContent('Outdated');
        expect(screen.getByTestId('field-localizable-badge-title')).toHaveTextContent('Localizable');
        expect(screen.getByLabelText(/Title/)).not.toBeDisabled();

        // Non-outdated localizable `subtitle` shows Localizable badge only
        expect(screen.queryByTestId('field-outdated-badge-subtitle')).not.toBeInTheDocument();
        expect(screen.getByTestId('field-localizable-badge-subtitle')).toHaveTextContent(
            'Localizable',
        );
    });

    it('preserves translated text in TranslationChangesDrawer and acknowledges only checked fields', async () => {
        const onSaveTranslation = vi.fn();

        render(
            <TranslationChangesDrawer
                open
                onOpenChange={vi.fn()}
                localization={localizationMeta}
                currentSiteCode="FR"
                currentData={{
                    title: 'Livraison statique Zero-JS',
                    subtitle: 'Pages rapides sans JS.',
                }}
                currentBodyMarkdown=""
                onSaveTranslation={onSaveTranslation}
            />,
        );

        // Existing French translation is loaded into the editable textarea (NEVER overwritten by EN!)
        const titleInput = screen.getByTestId('translation-input-title') as HTMLTextAreaElement;
        const subtitleInput = screen.getByTestId('translation-input-subtitle') as HTMLTextAreaElement;
        expect(titleInput.value).toBe('Livraison statique Zero-JS');
        expect(subtitleInput.value).toBe('Pages rapides sans JS.');

        // Translator edits ONLY title and checks ONLY title as "Mark as up to date"
        fireEvent.change(titleInput, {
            target: { value: 'Livraison statique Zero-JS en 2026' },
        });
        fireEvent.click(screen.getByTestId('translation-ack-checkbox-title'));

        expect(screen.getByTestId('translation-progress-count')).toHaveTextContent(
            '1 of 2 up to date',
        );

        fireEvent.click(screen.getByTestId('save-translation-btn'));
        await waitFor(() => expect(onSaveTranslation).toHaveBeenCalledTimes(1));
        expect(onSaveTranslation).toHaveBeenCalledWith({
            editedFields: { title: 'Livraison statique Zero-JS en 2026' },
            acknowledgedFields: ['title'],
        });
    });
});
