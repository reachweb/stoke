import * as React from 'react';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { TooltipProvider } from '@/components/ui/tooltip';
import { resetRealtimeForTests } from '@/lib/echo';

// ---------------------------------------------------------------------------
// Shared Inertia & Sonner Mocks
// ---------------------------------------------------------------------------

let mockPageProps: Record<string, unknown> = {};
const mockVisit = vi.fn();
const mockPost = vi.fn();
const mockReload = vi.fn();
const mockToastSuccess = vi.fn();
const mockToastError = vi.fn();

vi.mock('@inertiajs/react', () => ({
    Head: ({ title }: { title?: string }) => <title>{title}</title>,
    Link: ({
        href,
        children,
        className,
    }: {
        href: string;
        children: React.ReactNode;
        className?: string;
    }) => (
        <a href={href} className={className}>
            {children}
        </a>
    ),
    Deferred: ({
        data,
        fallback,
        children,
    }: {
        data: string | string[];
        fallback: React.ReactNode;
        children: React.ReactNode;
    }) => {
        const keys = Array.isArray(data) ? data : [data];
        const ready = keys.every((k) => mockPageProps[k] !== undefined);
        return <>{ready ? children : fallback}</>;
    },
    usePage: () => ({
        props: mockPageProps,
        flash: {},
    }),
    router: {
        visit: (...args: unknown[]) => mockVisit(...args),
        post: (...args: unknown[]) => mockPost(...args),
        reload: (...args: unknown[]) => mockReload(...args),
        on: () => () => {},
    },
}));

vi.mock('sonner', () => ({
    toast: Object.assign(vi.fn(), {
        success: (...args: unknown[]) => mockToastSuccess(...args),
        error: (...args: unknown[]) => mockToastError(...args),
        warning: vi.fn(),
        info: vi.fn(),
    }),
}));

import AiInboxPage, { type AiInboxPayload } from '@/pages/AiInbox/Index';
import GitIndexPage, { type GitIndexPayload } from '@/pages/Git/Index';
import SettingsTokensPage, { type SettingsTokensPayload } from '@/pages/Settings/Tokens';

function baseSharedProps(): Record<string, unknown> {
    return {
        brand: { name: 'Fieldnotes Journal', accentHex: '', cpPrefix: '/cp', version: '0.1.0' },
        auth: {
            user: {
                id: 1,
                name: 'Samira Malik',
                email: 'samira@fieldnotes.dev',
                initials: 'SM',
                isSuperAdmin: true,
                primaryRole: 'Super Admin',
                permissions: ['*'],
            },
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
        nav: {
            collections: [{ handle: 'articles', title: 'Articles', count: 4 }],
            taxonomies: [],
            globals: [],
            navigationsCount: 1,
            assetsCount: 12,
            git: { enabled: true, branch: 'main', ahead: 2, syncedLabel: '2 ahead' },
        },
        aiPendingCount: 1,
        flash: {},
    };
}

function renderWithProviders(ui: React.ReactElement) {
    return render(<TooltipProvider>{ui}</TooltipProvider>);
}

beforeEach(() => {
    vi.clearAllMocks();
    resetRealtimeForTests();
});

afterEach(() => {
    vi.restoreAllMocks();
});

// ===========================================================================
// 1. Git/Index.tsx (`T5.6`, Paraframe `frame:up1fxjped7`)
// ===========================================================================

describe('Git/Index.tsx (T5.6)', () => {
    const sampleGitPayload: GitIndexPayload = {
        summary: {
            isRepo: true,
            enabled: true,
            autoCommit: false,
            branch: 'main',
            detached: false,
            unborn: false,
            ahead: 2,
            behind: 0,
            hasUpstream: true,
            changedCount: 2,
            lastCommitAt: '2026-12-18T14:00:00Z',
            lastCommitRelative: '38m ago',
            lastCommitAuthor: 'Theo Brennan',
            syncedLabel: '2 ahead',
        },
        changes: [
            {
                path: 'content/articles/deploying-zero-js.md',
                dirPath: 'content/articles/',
                fileName: 'deploying-zero-js.md',
                status: 'modified',
                statusCode: 'M',
                category: 'content',
                categoryLabel: 'Content',
                staged: false,
                unstaged: true,
                additions: 2,
                deletions: 1,
                isBinary: false,
                byMcp: false,
                mcpActor: null,
            },
            {
                path: 'content/articles/q4-launch.md',
                dirPath: 'content/articles/',
                fileName: 'q4-launch.md',
                status: 'added',
                statusCode: 'A',
                category: 'content',
                categoryLabel: 'Content',
                staged: false,
                unstaged: true,
                additions: 4,
                deletions: 0,
                isBinary: false,
                byMcp: true,
                mcpActor: 'editorial-bot',
            },
        ],
        initialDiff: {
            path: 'content/articles/deploying-zero-js.md',
            status: 'modified',
            statusCode: 'M',
            isBinary: false,
            truncated: false,
            additions: 2,
            deletions: 1,
            hunks: [
                {
                    header: '@@ -1,3 +1,4 @@',
                    oldStart: 1,
                    oldLines: 3,
                    newStart: 1,
                    newLines: 4,
                    lines: [
                        { kind: 'context', oldLine: 1, newLine: 1, content: '---' },
                        { kind: 'removed', oldLine: 2, newLine: null, content: 'status: draft' },
                        { kind: 'added', oldLine: null, newLine: 2, content: 'status: published' },
                    ],
                },
            ],
            unified: '@@ -1,3 +1,4 @@\n ---\n-status: draft\n+status: published\n',
        },
        commits: [
            {
                hash: 'a3f9c21abcdef01234567890abcdef0123456789',
                shortHash: 'a3f9c21',
                summary: 'content: publish Designing a calmer control panel',
                body: null,
                authorName: 'Theo Brennan',
                authorEmail: 'theo@fieldnotes.dev',
                authorInitials: 'TB',
                committedAt: '2026-12-18T14:00:00Z',
                committedRelative: '38m ago',
                isUnpushed: true,
                isMcp: false,
                changedFiles: ['content/articles/calmer-cp.md'],
            },
            {
                hash: '7e1d04babcdef01234567890abcdef0123456789',
                shortHash: '7e1d04b',
                summary: 'content: draft Q4 product launch notes',
                body: null,
                authorName: 'editorial-bot via MCP',
                authorEmail: 'mcp@stoke.local',
                authorInitials: 'EM',
                committedAt: '2026-12-18T13:30:00Z',
                committedRelative: '1h ago',
                isUnpushed: true,
                isMcp: true,
                changedFiles: ['content/articles/q4-launch.md'],
            },
        ],
        suggestedCommitMessage: 'content: update 2 files',
        committer: { name: 'Samira Malik', email: 'samira@fieldnotes.dev', initials: 'SM' },
        canCommit: true,
        commitUrl: '/cp/git/commit',
        diffUrl: '/cp/git/diff',
    };

    it('renders grouped changes, MCP badge, unified/split diff toggle, recent commits, and submits commits cleanly', async () => {
        mockPageProps = { ...baseSharedProps(), ...sampleGitPayload };

        const fetchMock = vi.fn().mockResolvedValue({
            ok: true,
            status: 200,
            json: async () => ({ ok: true, message: 'Committed 2 changes on main (deadbee).' }),
        });
        vi.stubGlobal('fetch', fetchMock);

        renderWithProviders(<GitIndexPage />);

        expect(screen.getByText('deploying-zero-js.md')).toBeInTheDocument();
        expect(screen.getByText('q4-launch.md')).toBeInTheDocument();
        expect(screen.getByText('MCP')).toBeInTheDocument();
        expect(screen.getByTestId('git-diff-unified')).toBeInTheDocument();
        expect(screen.getByText('status: published')).toBeInTheDocument();

        // Switch to Split diff layout
        fireEvent.click(screen.getByRole('button', { name: /Split/i }));
        expect(screen.getByTestId('git-diff-split')).toBeInTheDocument();

        // Recent commits show both human & MCP commits with `not pushed` badge
        expect(screen.getByText('a3f9c21')).toBeInTheDocument();
        expect(screen.getByText('editorial-bot via MCP')).toBeInTheDocument();
        expect(screen.getAllByText('not pushed').length).toBeGreaterThanOrEqual(1);

        // Submit commit
        const submitBtn = screen.getByTestId('git-commit-submit');
        expect(submitBtn).toHaveTextContent('Commit 2 changes');
        fireEvent.click(submitBtn);

        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledWith(
                '/cp/git/commit',
                expect.objectContaining({ method: 'POST' }),
            );
        });
        expect(mockToastSuccess).toHaveBeenCalled();
    });

    it('shows failed-commit error alert when commit API returns an error', async () => {
        mockPageProps = { ...baseSharedProps(), ...sampleGitPayload };
        vi.stubGlobal(
            'fetch',
            vi.fn().mockResolvedValue({
                ok: false,
                status: 409,
                json: async () => ({
                    ok: false,
                    message: 'Git index lock remained busy after 5 attempts.',
                }),
            }),
        );

        renderWithProviders(<GitIndexPage />);
        fireEvent.click(screen.getByTestId('git-commit-submit'));

        const alert = await screen.findByTestId('git-commit-error');
        expect(alert).toHaveTextContent('Git index lock remained busy after 5 attempts.');
        expect(mockToastError).toHaveBeenCalled();
    });

    it('renders clean Nothing to commit empty state when working tree has zero changes', () => {
        mockPageProps = {
            ...baseSharedProps(),
            ...sampleGitPayload,
            changes: [],
            initialDiff: null,
            suggestedCommitMessage: '',
        };

        renderWithProviders(<GitIndexPage />);
        expect(screen.getByTestId('git-clean-state')).toHaveTextContent('Nothing to commit');
        expect(screen.queryByTestId('git-commit-submit')).not.toBeInTheDocument();
    });

    it('groups media assets with sidecars and handles added binary files in the diff view', () => {
        mockPageProps = {
            ...baseSharedProps(),
            ...sampleGitPayload,
            changes: [
                {
                    path: 'storage/app/public/assets/home/hero.png',
                    dirPath: 'storage/app/public/assets/home/',
                    fileName: 'hero.png',
                    status: 'added',
                    statusCode: 'A',
                    category: 'media',
                    categoryLabel: 'Media',
                    staged: false,
                    unstaged: true,
                    additions: 0,
                    deletions: 0,
                    isBinary: true,
                    byMcp: false,
                    mcpActor: null,
                },
                {
                    path: 'storage/app/public/assets/home/.meta/hero.png.yaml',
                    dirPath: 'storage/app/public/assets/home/.meta/',
                    fileName: 'hero.png.yaml',
                    status: 'added',
                    statusCode: 'A',
                    category: 'media',
                    categoryLabel: 'Media',
                    staged: false,
                    unstaged: true,
                    additions: 3,
                    deletions: 0,
                    isBinary: false,
                    byMcp: false,
                    mcpActor: null,
                },
            ],
            initialDiff: {
                path: 'storage/app/public/assets/home/hero.png',
                status: 'added',
                statusCode: 'A',
                isBinary: true,
                truncated: false,
                additions: 0,
                deletions: 0,
                hunks: [],
                unified: 'Binary file storage/app/public/assets/home/hero.png differs',
            },
            suggestedCommitMessage: 'media: update 2 files',
        };

        renderWithProviders(<GitIndexPage />);

        expect(screen.getByText('Media')).toBeInTheDocument();
        expect(screen.getByText('hero.png')).toBeInTheDocument();
        expect(screen.getByText('hero.png.yaml')).toBeInTheDocument();
        expect(screen.getByTestId('git-diff-binary')).toHaveTextContent('Binary file added');
        expect(screen.getByTestId('git-diff-binary-badge')).toHaveTextContent('Binary');
        expect(screen.queryByRole('group', { name: 'Diff view layout' })).not.toBeInTheDocument();
        expect(screen.getByTestId('git-commit-submit')).toHaveTextContent('Commit 2 changes');
    });

    it('hides the branch badge when the workspace is not a Git repository', () => {
        const shared = baseSharedProps();
        mockPageProps = {
            ...shared,
            nav: {
                ...(shared.nav as Record<string, unknown>),
                git: { enabled: false, branch: '', ahead: 0, syncedLabel: 'local files' },
            },
            ...sampleGitPayload,
            summary: {
                ...sampleGitPayload.summary,
                isRepo: false,
                enabled: false,
                autoCommit: false,
                branch: 'main',
                ahead: 0,
                behind: 0,
                hasUpstream: false,
                changedCount: 0,
                lastCommitAt: null,
                lastCommitRelative: null,
                lastCommitAuthor: null,
                syncedLabel: 'local files',
            },
            changes: [],
            initialDiff: null,
            commits: [],
            suggestedCommitMessage: '',
        };

        renderWithProviders(<GitIndexPage />);

        expect(screen.getByTestId('git-not-repo-state')).toHaveTextContent('Not a Git repository');
        const heading = screen.getByRole('heading', { name: 'Git', level: 1 });
        const header = heading.closest('header');
        expect(header).not.toBeNull();
        expect(header).not.toHaveTextContent('main');
    });
});

// ===========================================================================
// 2. AiInbox/Index.tsx (`T5.7`, Paraframe `frame:1f1inwko08`)
// ===========================================================================

describe('AiInbox/Index.tsx (T5.7)', () => {
    const sampleInboxPayload: AiInboxPayload = {
        activity: [
            {
                id: 101,
                toolName: 'upsert_entry',
                rawAction: 'mcp.tool.upsert_entry',
                actorId: 'mcp_token:4',
                actorLabel: 'editorial-bot',
                transport: 'streamable_http',
                transportBadge: 'HTTP PAT: editorial-bot',
                targetPath: 'content/collections/articles/q4-launch.md',
                summary: 'Upserted entry status=InReview',
                outcome: 'ok',
                statusKind: 'held',
                statusLabel: 'Held in review',
                durationMs: 4,
                createdAt: '2026-12-18T14:32:07Z',
                createdTimeLabel: '14:32:07',
                createdDayGroup: 'TODAY · DEC 18',
                createdRelative: '2m ago',
                linkedReviewId: 7,
            },
            {
                id: 100,
                toolName: 'validate_project',
                rawAction: 'mcp.tool.validate_project',
                actorId: 'local_stdio',
                actorLabel: 'stdio',
                transport: 'stdio',
                transportBadge: 'stdio',
                targetPath: null,
                summary: 'Blueprint check · 0 errors',
                outcome: 'ok',
                statusKind: 'passed',
                statusLabel: 'Passed',
                durationMs: 12,
                createdAt: '2026-12-18T14:31:52Z',
                createdTimeLabel: '14:31:52',
                createdDayGroup: 'TODAY · DEC 18',
                createdRelative: '3m ago',
                linkedReviewId: null,
            },
            {
                id: 99,
                toolName: 'upsert_asset',
                rawAction: 'mcp.tool.upsert_asset',
                actorId: 'mcp_token:4',
                actorLabel: 'editorial-bot',
                transport: 'streamable_http',
                transportBadge: 'HTTP PAT: editorial-bot',
                targetPath: 'assets/hero.png',
                summary: 'Exceeded size limit',
                outcome: 'error',
                statusKind: 'failed',
                statusLabel: 'Failed',
                durationMs: 2,
                createdAt: '2026-12-18T14:12:44Z',
                createdTimeLabel: '14:12:44',
                createdDayGroup: 'TODAY · DEC 18',
                createdRelative: '20m ago',
                linkedReviewId: null,
            },
        ],
        reviews: [
            {
                id: 7,
                entryId: '01JQ4LAUNCH000000000000001',
                collection: 'articles',
                collectionTitle: 'Articles',
                site: 'default',
                status: 'in_review',
                entryTitle: 'Q4 Product Launch Notes',
                entrySlug: 'q4-launch',
                entryUri: '/articles/q4-launch',
                entryExists: true,
                isNewEntry: true,
                isAiAuthored: true,
                actorLabel: 'editorial-bot',
                notes: 'Auto-downgraded by MCP draft policy',
                feedback: null,
                createdAt: '2026-12-18T14:32:07Z',
                createdTimeLabel: '14:32:07',
                createdRelative: '2m ago',
                decidedAt: null,
                beforeData: {},
                beforeBodyMarkdown: '',
                afterData: {
                    title: 'Q4 Product Launch Notes',
                    summary: 'What is changing in Fieldnotes on November 4.',
                },
                afterBodyMarkdown: '## Archive search\n\nSearch now covers every issue.',
                blueprintFields: [
                    { handle: 'title', display: 'Title', type: 'text' },
                    { handle: 'summary', display: 'Summary', type: 'textarea' },
                ],
                canApprove: true,
                canReject: true,
                editUrl: '/cp/collections/articles/entries/01JQ4LAUNCH000000000000001',
                approveUrl: '/cp/ai/reviews/7/approve',
                rejectUrl: '/cp/ai/reviews/7/reject',
                policyBannerTitle: 'Downgraded to In Review by Draft-Only Policy',
                policyBannerBody:
                    'editorial-bot asked to publish this entry. Draft-only policy held it in review.',
            },
        ],
        summary: {
            totalCallsToday: 3,
            totalCalls: 3,
            heldCount: 1,
            failedCount: 1,
            passedCount: 1,
            draftOnlyPolicy: true,
            canManageTokens: true,
        },
        tokensUrl: '/cp/settings/tokens',
    };

    it('renders timeline with polling fallback indicator, filters activity, displays FieldDiffViewer, and approves draft', async () => {
        mockPageProps = { ...baseSharedProps(), ...sampleInboxPayload };
        const fetchMock = vi.fn().mockResolvedValue({
            ok: true,
            status: 200,
            json: async () => ({
                ok: true,
                message: 'Approved and published "Q4 Product Launch Notes".',
            }),
        });
        vi.stubGlobal('fetch', fetchMock);

        renderWithProviders(<AiInboxPage />);

        // Reverb is disabled in tests -> degrades cleanly to Polling fallback badge
        expect(screen.getByTestId('reverb-status-polling')).toHaveTextContent('Polling fallback');
        expect(screen.getByTestId('ai-policy-banner')).toHaveTextContent(
            'Downgraded to In Review by Draft-Only Policy',
        );
        expect(screen.getAllByText('HTTP PAT: editorial-bot').length).toBeGreaterThanOrEqual(2);
        expect(screen.getByText('validate_project')).toBeInTheDocument();

        // Filter to Failed only
        fireEvent.click(screen.getByRole('button', { name: /Failed/i }));
        expect(screen.getByText('upsert_asset')).toBeInTheDocument();
        expect(screen.queryByText('validate_project')).not.toBeInTheDocument();

        // Approve & publish
        fireEvent.click(screen.getByTestId('btn-approve-publish'));
        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledWith(
                '/cp/ai/reviews/7/approve',
                expect.objectContaining({ method: 'POST' }),
            );
        });
        expect(mockToastSuccess).toHaveBeenCalled();
    });

    it('opens 480px confirm dialog for Reject & discard and posts rejection with reason', async () => {
        mockPageProps = { ...baseSharedProps(), ...sampleInboxPayload };
        const fetchMock = vi.fn().mockResolvedValue({
            ok: true,
            status: 200,
            json: async () => ({ ok: true, action: 'discarded', message: 'Rejected and discarded.' }),
        });
        vi.stubGlobal('fetch', fetchMock);

        renderWithProviders(<AiInboxPage />);

        fireEvent.click(screen.getByTestId('btn-reject-review'));
        const reasonInput = await screen.findByLabelText(/Rejection note/i);
        fireEvent.change(reasonInput, { target: { value: 'Needs human verification.' } });
        fireEvent.click(screen.getByTestId('confirm-reject-btn'));

        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledWith(
                '/cp/ai/reviews/7/reject',
                expect.objectContaining({ method: 'POST' }),
            );
        });
        const body = JSON.parse((fetchMock.mock.calls[0][1] as { body: string }).body);
        expect(body.reason).toBe('Needs human verification.');
    });

    it('renders calm empty state when zero pending reviews exist', () => {
        mockPageProps = {
            ...baseSharedProps(),
            ...sampleInboxPayload,
            activity: [],
            reviews: [],
            summary: { ...sampleInboxPayload.summary, heldCount: 0, totalCallsToday: 0 },
        };

        renderWithProviders(<AiInboxPage />);
        expect(screen.getByTestId('ai-inbox-empty')).toHaveTextContent('Inbox is clear');
        expect(screen.getByTestId('mcp-activity-empty')).toBeInTheDocument();
    });
});

// ===========================================================================
// 3. Settings/Tokens.tsx (`T5.7`, Paraframe `g9a0kmamko`, `2k6d5bpipq`, `0ng9zwo0tn`)
// ===========================================================================

describe('Settings/Tokens.tsx (T5.7)', () => {
    const sampleTokensPayload: SettingsTokensPayload = {
        tokens: [
            {
                id: 11,
                name: 'editorial-bot',
                tokenPrefix: 'stoke_pat_9f2cE7',
                scopes: ['mcp:read', 'mcp:schema', 'mcp:write', 'mcp:publish'],
                draftOnly: true,
                rateLimitRpm: 60,
                lastUsedAt: '2026-12-18T10:42:00Z',
                lastUsedLabel: 'Today, 10:42',
                expiresAt: '2027-03-18T10:42:00Z',
                expiresLabel: 'Mar 18, 2027',
                revokedAt: null,
                status: 'active',
                createdAt: '2026-12-18T09:00:00Z',
                revokeUrl: '/cp/settings/tokens/11',
            },
            {
                id: 10,
                name: 'old-importer',
                tokenPrefix: 'stoke_pat_7d5e10',
                scopes: ['mcp:read', 'mcp:write'],
                draftOnly: true,
                rateLimitRpm: 60,
                lastUsedAt: '2026-10-02T14:11:00Z',
                lastUsedLabel: 'Oct 02, 14:11',
                expiresAt: null,
                expiresLabel: 'Revoked',
                revokedAt: '2026-11-01T00:00:00Z',
                status: 'revoked',
                createdAt: '2026-09-01T09:00:00Z',
                revokeUrl: '/cp/settings/tokens/10',
            },
        ],
        activeCount: 1,
        revokedCount: 1,
        draftOnlyPolicy: true,
        mcpEndpointUrl: 'https://fieldnotes.dev/mcp',
        mcpHttpPath: '/mcp',
        defaultRateLimitRpm: 60,
        snippets: {
            claudeCode: '{"mcpServers":{"stoke":{"type":"http"}}}',
            cursor: '{"mcpServers":{"stoke":{"url":"https://fieldnotes.dev/mcp"}}}',
            curl: 'curl -X POST https://fieldnotes.dev/mcp',
            stdio: '{"mcpServers":{"stoke":{"command":"stoke","args":["mcp"]}}}',
        },
        createUrl: '/cp/settings/tokens',
        policyUrl: '/cp/settings/tokens/policy',
        settingsUrl: '/cp/settings',
    };

    it('creates a token, displays the one-time secret once, copies it, and clears it on close', async () => {
        mockPageProps = { ...baseSharedProps(), ...sampleTokensPayload };

        const writeText = vi.fn().mockResolvedValue(undefined);
        Object.defineProperty(navigator, 'clipboard', {
            value: { writeText },
            configurable: true,
        });

        const mintedSecret = 'stoke_pat_ONE_TIME_SECRET_TOKEN_VALUE_1234567890';
        const fetchMock = vi.fn().mockResolvedValue({
            ok: true,
            status: 201,
            json: async () => ({
                ok: true,
                token: mintedSecret,
                record: {
                    ...sampleTokensPayload.tokens[0],
                    id: 12,
                    name: 'release-notes-bot',
                    tokenPrefix: 'stoke_pat_ONE_TI',
                    scopes: ['mcp:read', 'mcp:write'],
                },
                snippets: {
                    claudeCode: `{"Authorization": "Bearer ${mintedSecret}"}`,
                    cursor: `{"Authorization": "Bearer ${mintedSecret}"}`,
                    curl: `curl -H "Authorization: Bearer ${mintedSecret}"`,
                    stdio: '{"command":"stoke","args":["mcp"]}',
                },
            }),
        });
        vi.stubGlobal('fetch', fetchMock);

        renderWithProviders(<SettingsTokensPage />);

        // Active & revoked rows rendered
        expect(screen.getByText('editorial-bot')).toBeInTheDocument();
        expect(screen.getByText('old-importer')).toBeInTheDocument();
        expect(screen.getByText('Revoked')).toBeInTheDocument();

        // Open Create token modal (`frame:2k6d5bpipq`)
        fireEvent.click(screen.getByTestId('btn-open-create-token'));
        const nameInput = await screen.findByLabelText(/^Name$/i);
        fireEvent.change(nameInput, { target: { value: 'release-notes-bot' } });

        // Opt-in `mcp:submissions` PII scope is present, unchecked by default, and carries warning badge
        const submissionsCheckbox = screen.getByRole('checkbox', { name: 'mcp:submissions' });
        expect(submissionsCheckbox).not.toBeChecked();
        expect(screen.getByTestId('mcp-submissions-pii-warning')).toHaveTextContent(
            /Visitor PII/i,
        );

        // Site-wide draft-only policy locks per-token draft-only switch ON
        expect(
            screen.getByText(/Locked on by the site-wide draft-only policy/i),
        ).toBeInTheDocument();

        // Submit form
        fireEvent.click(screen.getByTestId('btn-submit-create-token'));

        // One-time reveal dialog appears (`frame:0ng9zwo0tn`)
        const secretInput = (await screen.findByTestId('created-token-value')) as HTMLInputElement;
        expect(secretInput.value).toBe(mintedSecret);
        expect(screen.getByText(/Copy it now\. You won't see it again\./i)).toBeInTheDocument();

        // Copy token
        fireEvent.click(screen.getByTestId('btn-copy-created-token'));
        await waitFor(() => expect(writeText).toHaveBeenCalledWith(mintedSecret));

        // Done closes dialog and purges plaintext from DOM
        fireEvent.click(screen.getByTestId('btn-done-token-reveal'));
        await waitFor(() => {
            expect(screen.queryByTestId('created-token-value')).not.toBeInTheDocument();
        });
    });

    it('toggles site-wide draft-only agent policy live', async () => {
        mockPageProps = { ...baseSharedProps(), ...sampleTokensPayload };
        const fetchMock = vi.fn().mockResolvedValue({
            ok: true,
            status: 200,
            json: async () => ({ ok: true, draftOnlyPolicy: false, message: 'Disabled.' }),
        });
        vi.stubGlobal('fetch', fetchMock);

        renderWithProviders(<SettingsTokensPage />);
        fireEvent.click(screen.getByTestId('switch-draft-only-policy'));

        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledWith(
                '/cp/settings/tokens/policy',
                expect.objectContaining({ method: 'PUT' }),
            );
        });
    });

    it('opens 480px confirm dialog to revoke an active token and sends DELETE', async () => {
        mockPageProps = { ...baseSharedProps(), ...sampleTokensPayload };
        const fetchMock = vi.fn().mockResolvedValue({
            ok: true,
            status: 200,
            json: async () => ({ ok: true, id: 11, message: 'Revoked editorial-bot.' }),
        });
        vi.stubGlobal('fetch', fetchMock);

        renderWithProviders(<SettingsTokensPage />);

        // Open Radix DropdownMenu via keyboard Enter on the actions trigger
        const trigger = screen.getByTestId('token-actions-11');
        fireEvent.keyDown(trigger, { key: 'Enter' });

        const revokeMenuItem = await screen.findByText('Revoke token');
        fireEvent.click(revokeMenuItem);

        const confirmBtn = await screen.findByTestId('btn-confirm-revoke-token');
        expect(screen.getByText(/immediately cuts off any AI agent/i)).toBeInTheDocument();
        fireEvent.click(confirmBtn);

        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledWith(
                '/cp/settings/tokens/11',
                expect.objectContaining({ method: 'DELETE' }),
            );
        });
        expect(mockToastSuccess).toHaveBeenCalled();
    });
});
