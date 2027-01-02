import * as React from 'react';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
    SettingsDesktopNavRail,
    SettingsMobileNavBar,
} from '@/components/settings/SettingsNavRail';
import { TooltipProvider } from '@/components/ui/tooltip';
import { StudioLayout } from '@/layouts/StudioLayout';
import { resetRealtimeForTests } from '@/lib/echo';

// ---------------------------------------------------------------------------
// Shared Inertia & Sonner Mocks
// ---------------------------------------------------------------------------

let mockPageProps: Record<string, unknown> = {};
const mockVisit = vi.fn();
const mockPost = vi.fn();
const mockReload = vi.fn();
const mockToast = vi.fn();
const mockToastSuccess = vi.fn();
const mockToastError = vi.fn();
const mockToastWarning = vi.fn();

vi.mock('@inertiajs/react', () => ({
    Head: ({ title }: { title?: string }) => <title>{title}</title>,
    Link: ({
        href,
        children,
        className,
        ...rest
    }: {
        href: string;
        children: React.ReactNode;
        className?: string;
        [key: string]: unknown;
    }) => (
        <a href={href} className={className} {...rest}>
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
    toast: Object.assign((...args: unknown[]) => mockToast(...args), {
        success: (...args: unknown[]) => mockToastSuccess(...args),
        error: (...args: unknown[]) => mockToastError(...args),
        warning: (...args: unknown[]) => mockToastWarning(...args),
        info: vi.fn(),
    }),
}));

import GitIndexPage from '@/pages/Git/Index';
import SettingsGitPage from '@/pages/Settings/Git';
import type {
    GitActiveConflictDto,
    GitIndexPayload,
    GitPushConfigDto,
    GitRemoteInfo,
    GitSyncRunRowDto,
    SettingsGitPayload,
} from '@/types/git';

function baseSharedProps(gitNavOverrides?: Record<string, unknown>): Record<string, unknown> {
    return {
        brand: { name: 'Fieldnotes Journal', accentHex: '', cpPrefix: '/cp', version: '0.1.0' },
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
        nav: {
            collections: [{ handle: 'articles', title: 'Articles', entryCount: 4 }],
            taxonomies: [],
            globals: [],
            navigationsCount: 1,
            assetsCount: 12,
            git: {
                enabled: true,
                isRepo: true,
                branch: 'main',
                ahead: 2,
                behind: 0,
                syncing: false,
                hasConflict: false,
                syncedLabel: 'synced 2m ago',
                ...gitNavOverrides,
            },
        },
        aiPendingCount: 3,
        flash: {},
        errors: {},
    };
}

function sampleRemote(overrides?: Partial<GitRemoteInfo>): GitRemoteInfo {
    return {
        name: 'origin',
        url: 'https://github.com/reachweb/fieldnotes-journal.git',
        protocol: 'https',
        host: 'github.com',
        path: 'reachweb/fieldnotes-journal.git',
        hasEmbeddedCredentials: false,
        upstreamRef: 'origin/main',
        githubRepo: { owner: 'reachweb', repo: 'fieldnotes-journal' },
        isGithubCom: true,
        ...overrides,
    };
}

function samplePushConfig(overrides?: Partial<GitPushConfigDto>): GitPushConfigDto {
    return {
        enabled: true,
        branch: 'main',
        remote: 'origin',
        autoCommit: true,
        autoPush: true,
        trackMedia: true,
        commitTemplate: 'content({collection}): {action} {slug}',
        batchCommitTemplate: 'content: batch update ({count} changes)',
        queueEnabled: true,
        dispatchDelaySeconds: 60,
        inProcessFallback: false,
        pushMode: 'direct',
        prBranch: 'stoke/content',
        prBranchPrefix: 'stoke/',
        prDraft: false,
        conflictStrategy: 'rebase_then_pr',
        commitCiSkip: false,
        authMethod: 'github_app',
        githubAppId: '948210',
        githubInstallationId: '51829403',
        githubApiBaseUrl: null,
        username: 'x-access-token',
        botName: null,
        botEmail: null,
        sshKnownHostsPath: null,
        secrets: {
            githubAppPrivateKeyConfigured: true,
            tokenConfigured: false,
            sshPrivateKeyConfigured: false,
        },
        authReady: true,
        ...overrides,
    };
}

function sampleSyncRuns(): GitSyncRunRowDto[] {
    return [
        {
            id: 4,
            runId: 'run-queued',
            trigger: 'auto_debounced',
            mode: 'commit_and_push',
            status: 'queued',
            remote: 'origin',
            branch: 'main',
            targetBranch: null,
            commitHash: null,
            shortHash: null,
            commitsPushed: 0,
            prUrl: null,
            prNumber: null,
            conflictedFiles: [],
            triggeredByUserId: 1,
            triggeredByName: 'Theo Brennan',
            attempts: 0,
            durationMs: null,
            errorCode: null,
            errorMessage: null,
            dispatchedAt: '2026-12-28T11:30:00Z',
            dispatchedRelative: 'just now',
            completedAt: null,
            completedRelative: null,
            canRetry: false,
            retryUrl: '/cp/git/sync/run-queued/retry',
        },
        {
            id: 3,
            runId: 'run-pr',
            trigger: 'manual',
            mode: 'pull_request',
            status: 'pr_opened',
            remote: 'origin',
            branch: 'stoke/content',
            targetBranch: 'main',
            commitHash: 'a3f9c21000000000000000000000000000000000',
            shortHash: 'a3f9c21',
            commitsPushed: 1,
            prUrl: 'https://github.com/reachweb/fieldnotes-journal/pull/48',
            prNumber: 48,
            conflictedFiles: [],
            triggeredByUserId: 1,
            triggeredByName: 'Theo Brennan',
            attempts: 1,
            durationMs: 1200,
            errorCode: null,
            errorMessage: null,
            dispatchedAt: '2026-12-28T10:30:00Z',
            dispatchedRelative: '1h ago',
            completedAt: '2026-12-28T10:30:02Z',
            completedRelative: '1h ago',
            canRetry: false,
            retryUrl: '/cp/git/sync/run-pr/retry',
        },
        {
            id: 2,
            runId: 'run-failed',
            trigger: 'auto_debounced',
            mode: 'push_only',
            status: 'failed',
            remote: 'origin',
            branch: 'main',
            targetBranch: null,
            commitHash: null,
            shortHash: null,
            commitsPushed: 0,
            prUrl: null,
            prNumber: null,
            conflictedFiles: [],
            triggeredByUserId: null,
            triggeredByName: null,
            attempts: 3,
            durationMs: 30000,
            errorCode: 'network_error',
            errorMessage: 'Network timeout contacting github.com',
            dispatchedAt: '2026-12-28T08:30:00Z',
            dispatchedRelative: '3h ago',
            completedAt: '2026-12-28T08:31:00Z',
            completedRelative: '3h ago',
            canRetry: true,
            retryUrl: '/cp/git/sync/run-failed/retry',
        },
        {
            id: 1,
            runId: 'run-pushed',
            trigger: 'manual',
            mode: 'push_only',
            status: 'pushed',
            remote: 'origin',
            branch: 'main',
            targetBranch: null,
            commitHash: 'c52b8e9000000000000000000000000000000000',
            shortHash: 'c52b8e9',
            commitsPushed: 2,
            prUrl: null,
            prNumber: null,
            conflictedFiles: [],
            triggeredByUserId: 1,
            triggeredByName: 'Theo Brennan',
            attempts: 1,
            durationMs: 800,
            errorCode: null,
            errorMessage: null,
            dispatchedAt: '2026-12-27T11:30:00Z',
            dispatchedRelative: 'Yesterday',
            completedAt: '2026-12-27T11:30:01Z',
            completedRelative: 'Yesterday',
            canRetry: false,
            retryUrl: '/cp/git/sync/run-pushed/retry',
        },
    ];
}

function sampleGitIndexPayload(overrides?: Partial<GitIndexPayload>): GitIndexPayload {
    return {
        summary: {
            isRepo: true,
            enabled: true,
            autoCommit: true,
            branch: 'main',
            detached: false,
            unborn: false,
            ahead: 2,
            behind: 1,
            hasUpstream: true,
            changedCount: 1,
            lastCommitAt: '2026-12-28T10:50:00Z',
            lastCommitRelative: '38m ago',
            lastCommitAuthor: 'Theo Brennan',
            syncedLabel: '2 ahead',
        },
        changes: [
            {
                path: 'content/articles/2026-12-deploying-zero-js-sites.md',
                dirPath: 'content/articles/',
                fileName: '2026-12-deploying-zero-js-sites.md',
                status: 'modified',
                statusCode: 'M',
                category: 'content',
                categoryLabel: 'Content',
                staged: false,
                unstaged: true,
                additions: 7,
                deletions: 4,
                isBinary: false,
                byMcp: false,
                mcpActor: null,
            },
        ],
        initialDiff: {
            path: 'content/articles/2026-12-deploying-zero-js-sites.md',
            status: 'modified',
            statusCode: 'M',
            isBinary: false,
            truncated: false,
            additions: 7,
            deletions: 4,
            hunks: [
                {
                    header: '@@ -1,3 +1,3 @@',
                    oldStart: 1,
                    oldLines: 3,
                    newStart: 1,
                    newLines: 3,
                    lines: [{ kind: 'added', oldLine: null, newLine: 1, content: 'status: published' }],
                },
            ],
            unified: '+status: published\n',
        },
        commits: [],
        suggestedCommitMessage: 'content: update 2026-12-deploying-zero-js-sites',
        committer: { name: 'Theo Brennan', email: 'theo@fieldnotes.dev', initials: 'TB' },
        canCommit: true,
        canPush: true,
        canManageGit: true,
        remote: sampleRemote(),
        remotes: [sampleRemote()],
        pushConfig: samplePushConfig(),
        workerHealth: {
            queueConnection: 'database',
            isSyncQueue: false,
            queuedCount: 0,
            oldestQueuedSeconds: null,
            workerLikelyIdle: false,
            hint: null,
        },
        pendingMutationsCount: 0,
        activeConflict: null,
        syncRuns: sampleSyncRuns(),
        commitUrl: '/cp/git/commit',
        diffUrl: '/cp/git/diff',
        pushUrl: '/cp/git/push',
        fetchUrl: '/cp/git/fetch',
        conflictPushBranchUrl: '/cp/git/conflict/push-branch',
        testConnectionUrl: '/cp/git/test-connection',
        gitSettingsUrl: '/cp/settings/git',
        ...overrides,
    };
}

function sampleSettingsGitPayload(
    overrides?: Partial<SettingsGitPayload>,
): SettingsGitPayload {
    return {
        gitSettings: samplePushConfig(),
        remote: sampleRemote(),
        remotes: [sampleRemote()],
        summary: {
            isRepo: true,
            enabled: true,
            autoCommit: true,
            branch: 'main',
            detached: false,
            unborn: false,
            ahead: 2,
            behind: 0,
            hasUpstream: true,
            changedCount: 0,
            lastCommitAt: null,
            lastCommitRelative: null,
            lastCommitAuthor: null,
            syncedLabel: '2 ahead',
        },
        workerHealth: {
            queueConnection: 'database',
            isSyncQueue: false,
            queuedCount: 0,
            oldestQueuedSeconds: null,
            workerLikelyIdle: false,
            hint: null,
        },
        lastSaved: {
            dateLabel: 'Dec 28',
            relativeLabel: '4m ago',
            actor: 'Theo Brennan',
            commitHash: 'a3f9c21',
        },
        configPath: 'config/stoke.yaml',
        saveUrl: '/cp/settings/git',
        testConnectionUrl: '/cp/git/test-connection',
        gitUrl: '/cp/git',
        settingsUrl: '/cp/settings',
        aiSettingsUrl: '/cp/settings/ai',
        tokensUrl: '/cp/settings/tokens',
        ...overrides,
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
// 1. Git/Index.tsx — Push, Fetch, Sync Activity & Recovery (`T9.6`)
// ===========================================================================

describe('Git/Index.tsx Wave 4 push, sync activity & recovery (T9.6)', () => {
    it('renders remote badge, auto-sync pill, push/fetch actions, and live sync activity table', async () => {
        mockPageProps = {
            ...baseSharedProps(),
            ...sampleGitIndexPayload({ pendingMutationsCount: 2 }),
        };

        const fetchMock = vi.fn().mockResolvedValue({
            ok: true,
            status: 200,
            json: async () => ({ ok: true, message: 'Fetched origin/main (2 ahead, 1 behind).' }),
        });
        vi.stubGlobal('fetch', fetchMock);

        renderWithProviders(<GitIndexPage />);

        expect(screen.getByTestId('git-remote-badge')).toHaveTextContent(
            'origin · reachweb/fieldnotes-journal',
        );
        expect(screen.getByTestId('git-autosync-pill')).toHaveTextContent('Auto-sync · 60s queue');
        expect(screen.getByTestId('git-pending-mutations-pill')).toHaveTextContent(
            '2 edits queued',
        );
        expect(screen.getByText(/2 ahead of origin · 1 behind/)).toBeInTheDocument();

        // Sync activity rows
        expect(screen.getByTestId('git-sync-activity-card')).toBeInTheDocument();
        expect(screen.getByText('Queued')).toBeInTheDocument();
        const prLink = screen.getByRole('link', { name: 'PR #48 open' });
        expect(prLink).toHaveAttribute(
            'href',
            'https://github.com/reachweb/fieldnotes-journal/pull/48',
        );
        expect(prLink).toHaveAttribute('rel', 'noopener noreferrer');
        expect(screen.getByText('Network timeout contacting github.com')).toBeInTheDocument();
        expect(screen.getByText('c52b8e9')).toBeInTheDocument();

        // Fetch button invokes POST /cp/git/fetch
        fireEvent.click(screen.getByTestId('git-fetch-btn'));
        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledWith(
                '/cp/git/fetch',
                expect.objectContaining({ method: 'POST' }),
            );
            expect(mockToastSuccess).toHaveBeenCalledWith(
                'Fetched origin/main (2 ahead, 1 behind).',
            );
            expect(mockReload).toHaveBeenCalled();
        });

        // Push button invokes POST /cp/git/push with push_only mode
        fetchMock.mockResolvedValueOnce({
            ok: true,
            status: 202,
            json: async () => ({ ok: true, queued: true, message: 'Git push queued.' }),
        });
        fireEvent.click(screen.getByTestId('git-push-btn'));
        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledWith(
                '/cp/git/push',
                expect.objectContaining({
                    method: 'POST',
                    body: JSON.stringify({ mode: 'push_only' }),
                }),
            );
            expect(mockToastSuccess).toHaveBeenCalledWith('Git push queued.');
        });
    });

    it('supports Push after commit checkbox and warns cleanly on partial push failure', async () => {
        mockPageProps = {
            ...baseSharedProps(),
            ...sampleGitIndexPayload(),
        };

        const fetchMock = vi.fn().mockResolvedValue({
            ok: true,
            status: 200,
            json: async () => ({
                ok: true,
                pushed: false,
                message: 'Committed locally, but push failed.',
            }),
        });
        vi.stubGlobal('fetch', fetchMock);

        renderWithProviders(<GitIndexPage />);

        const checkbox = screen.getByTestId('git-push-after-commit');
        fireEvent.click(checkbox);
        expect(screen.getByTestId('git-commit-submit')).toHaveTextContent(
            'Commit & push 1 change',
        );

        fireEvent.click(screen.getByTestId('git-commit-submit'));
        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledWith(
                '/cp/git/commit',
                expect.objectContaining({
                    method: 'POST',
                    body: expect.stringContaining('"push":true'),
                }),
            );
            expect(mockToastWarning).toHaveBeenCalledWith(
                'Committed locally, but push failed.',
            );
        });
    });

    it('renders conflict & protected-branch recovery banner, idle worker note, and triggers recovery & retry actions', async () => {
        const conflict: GitActiveConflictDto = {
            runId: 'run-conflict-1',
            kind: 'rebase_conflict',
            branch: 'main',
            remote: 'origin',
            errorCode: 'rebase_conflict',
            message:
                'Remote origin/main has 1 newer commit that overlaps with your local changes. Automatic rebase aborted cleanly so no conflict markers were written to disk.',
            conflictedFiles: [
                'content/articles/2026-12-deploying-zero-js-sites.md',
                'blueprints/collections/article.yaml',
            ],
            canOpenPr: true,
            occurredAt: '2026-12-28T11:30:00Z',
            occurredRelative: 'just now',
            pushBranchUrl: '/cp/git/conflict/push-branch',
            retryUrl: '/cp/git/sync/run-conflict-1/retry',
        };

        mockPageProps = {
            ...baseSharedProps(),
            ...sampleGitIndexPayload({
                activeConflict: conflict,
                workerHealth: {
                    queueConnection: 'database',
                    isSyncQueue: false,
                    queuedCount: 1,
                    oldestQueuedSeconds: 180,
                    workerLikelyIdle: true,
                    hint: 'Queue worker idle? 1 sync job queued > 2m — verify stoke queue:work --queue=default,workflows,webhooks,ai,git',
                },
            }),
        };

        const fetchMock = vi.fn().mockResolvedValue({
            ok: true,
            status: 200,
            json: async () => ({
                ok: true,
                prNumber: 49,
                message: 'Pushed branch stoke/conflict-01 and opened Pull Request #49.',
            }),
        });
        vi.stubGlobal('fetch', fetchMock);

        renderWithProviders(<GitIndexPage />);

        const banner = screen.getByTestId('git-recovery-banner');
        expect(banner).toHaveTextContent('Push to main blocked — remote diverged');
        expect(screen.getByTestId('git-conflict-files')).toHaveTextContent(
            'blueprints/collections/article.yaml',
        );
        expect(screen.getByTestId('git-worker-idle-banner')).toHaveTextContent(
            'stoke queue:work',
        );

        // Push to branch & open PR
        fireEvent.click(screen.getByTestId('git-conflict-open-pr-btn'));
        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledWith(
                '/cp/git/conflict/push-branch',
                expect.objectContaining({
                    method: 'POST',
                    body: JSON.stringify({ runId: 'run-conflict-1' }),
                }),
            );
            expect(mockToastSuccess).toHaveBeenCalledWith(
                'Pushed branch stoke/conflict-01 and opened Pull Request #49.',
            );
        });

        // Row-level Retry on failed sync run
        fetchMock.mockResolvedValueOnce({
            ok: true,
            status: 202,
            json: async () => ({ ok: true, message: 'Retry queued in background worker.' }),
        });
        fireEvent.click(screen.getByTestId('git-sync-retry-run-failed'));
        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledWith(
                '/cp/git/sync/run-failed/retry',
                expect.objectContaining({ method: 'POST' }),
            );
            expect(mockToastSuccess).toHaveBeenCalledWith('Retry queued in background worker.');
        });
    });

    it('hides remote push/retry controls when canPush is false and refuses javascript: PR links', () => {
        const unsafeRun: GitSyncRunRowDto = {
            ...sampleSyncRuns()[1],
            runId: 'run-unsafe-pr',
            prUrl: 'javascript:alert(1)',
            prNumber: 99,
        };
        mockPageProps = {
            ...baseSharedProps(),
            ...sampleGitIndexPayload({
                canPush: false,
                remote: sampleRemote({ hasEmbeddedCredentials: true }),
                syncRuns: [unsafeRun, sampleSyncRuns()[2]],
            }),
        };

        renderWithProviders(<GitIndexPage />);

        expect(screen.queryByTestId('git-push-btn')).not.toBeInTheDocument();
        expect(screen.queryByTestId('git-fetch-btn')).not.toBeInTheDocument();
        expect(screen.queryByTestId('git-push-after-commit')).not.toBeInTheDocument();
        expect(screen.queryByTestId('git-sync-retry-run-failed')).not.toBeInTheDocument();
        expect(screen.getByTestId('git-embedded-creds-warning')).toBeInTheDocument();
        // Unsafe PR scheme must render as plain text, never an anchor
        expect(screen.queryByRole('link', { name: 'PR #99 open' })).not.toBeInTheDocument();
        expect(screen.getByText('PR #99 open')).toBeInTheDocument();
    });

    it('disables Push when authReady is false and renders protected-branch guidance', () => {
        mockPageProps = {
            ...baseSharedProps(),
            ...sampleGitIndexPayload({
                pushConfig: samplePushConfig({ authReady: false, pushMode: 'pull_request' }),
                activeConflict: {
                    runId: 'run-gh006',
                    kind: 'protected_branch',
                    branch: 'main',
                    remote: 'origin',
                    errorCode: 'protected_branch',
                    message: 'Protected branch hook declined (GH006).',
                    conflictedFiles: [],
                    canOpenPr: true,
                    occurredAt: '2026-12-28T11:30:00Z',
                    occurredRelative: 'just now',
                    pushBranchUrl: '/cp/git/conflict/push-branch',
                    retryUrl: '/cp/git/sync/run-gh006/retry',
                },
            }),
        };

        renderWithProviders(<GitIndexPage />);

        expect(screen.getByTestId('git-push-btn')).toBeDisabled();
        expect(screen.getByTestId('git-recovery-banner')).toHaveTextContent(
            'Push to main blocked — branch is protected',
        );
        expect(
            screen.getByRole('link', { name: 'Switch to Pull Request mode in Settings' }),
        ).toHaveAttribute('href', '/cp/settings/git');
    });

    it('sends mode=push_only when clicking Push PR in pull_request mode so git.push-only users succeed', async () => {
        mockPageProps = {
            ...baseSharedProps(),
            ...sampleGitIndexPayload({
                canCommit: false,
                canPush: true,
                pushConfig: samplePushConfig({ authReady: true, pushMode: 'pull_request' }),
            }),
        };

        const fetchMock = vi.fn().mockResolvedValue({
            ok: true,
            status: 200,
            json: async () => ({ ok: true, message: 'Opened PR.' }),
        });
        vi.stubGlobal('fetch', fetchMock);

        renderWithProviders(<GitIndexPage />);
        fireEvent.click(screen.getByTestId('git-push-btn'));

        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledWith(
                '/cp/git/push',
                expect.objectContaining({
                    method: 'POST',
                    body: JSON.stringify({ mode: 'push_only' }),
                }),
            );
        });
    });
});

// ===========================================================================
// 2. Settings/Git.tsx (`T9.6`, Paraframe `frame:9ul5skf7tl`)
// ===========================================================================

describe('Settings/Git.tsx Wave 4 Git & GitHub remote settings (T9.6)', () => {
    it('renders strictly secret-free UI with .env status table, switches auth methods, and saves without secrets', async () => {
        mockPageProps = {
            ...baseSharedProps(),
            ...sampleSettingsGitPayload(),
        };

        const fetchMock = vi.fn().mockResolvedValue({
            ok: true,
            status: 200,
            json: async () => ({
                ok: true,
                gitSettings: samplePushConfig({
                    pushMode: 'pull_request',
                    prDraft: true,
                    dispatchDelaySeconds: 45,
                }),
                envOverrides: ['STOKE_GIT_AUTO_PUSH'],
                message: 'Saved, but STOKE_GIT_AUTO_PUSH remains active.',
            }),
        });
        vi.stubGlobal('fetch', fetchMock);

        const { container } = renderWithProviders(<SettingsGitPage />);

        // Zero password/secret inputs anywhere on the page
        expect(container.querySelectorAll('input[type="password"]')).toHaveLength(0);

        // Read-only .env presence table
        expect(screen.getByTestId('secret-row-github-app')).toHaveTextContent('Configured');
        expect(screen.getByTestId('secret-row-pat')).toHaveTextContent('Not set');
        expect(screen.getByTestId('secret-row-ssh')).toHaveTextContent('Not set');

        // Save button disabled until dirty
        const saveBtn = screen.getByTestId('settings-git-save-btn');
        expect(saveBtn).toBeDisabled();

        // Auth method switcher renders conditional fields + read-only SSH known hosts
        const authSelect = screen.getByTestId('select-git-auth-method');
        fireEvent.change(authSelect, { target: { value: 'pat' } });
        expect(screen.getByTestId('input-git-username')).toBeInTheDocument();

        fireEvent.change(authSelect, { target: { value: 'ssh_deploy_key' } });
        expect(screen.getByTestId('ssh-known-hosts-readonly')).toHaveTextContent(
            'Pinned GitHub host keys (built-in)',
        );

        fireEvent.change(authSelect, { target: { value: 'github_app' } });
        expect(screen.getByTestId('input-git-app-id')).toHaveValue('948210');

        // Modify publishing settings & debounce
        fireEvent.change(screen.getByTestId('select-git-push-mode'), {
            target: { value: 'pull_request' },
        });
        fireEvent.click(screen.getByTestId('switch-git-pr-draft'));
        fireEvent.change(screen.getByTestId('input-git-debounce'), {
            target: { value: '45' },
        });

        // Test connection must disable while unsaved changes exist
        expect(screen.getByTestId('btn-test-git-connection')).toBeDisabled();
        expect(saveBtn).toBeEnabled();

        fireEvent.click(saveBtn);
        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledWith(
                '/cp/settings/git',
                expect.objectContaining({ method: 'PUT' }),
            );
        });

        // Verify submitted JSON never includes secret keys or sshKnownHostsPath
        const putCall = fetchMock.mock.calls.find((c) => c[0] === '/cp/settings/git');
        const sentPayload = JSON.parse(String(putCall?.[1]?.body)) as Record<string, unknown>;
        expect(sentPayload.pushMode).toBe('pull_request');
        expect(sentPayload.prDraft).toBe(true);
        expect(sentPayload.dispatchDelaySeconds).toBe(45);
        expect(sentPayload).not.toHaveProperty('token');
        expect(sentPayload).not.toHaveProperty('githubAppPrivateKey');
        expect(sentPayload).not.toHaveProperty('sshPrivateKey');
        expect(sentPayload).not.toHaveProperty('sshKnownHostsPath');

        await waitFor(() => {
            expect(screen.getByTestId('settings-git-env-overrides')).toHaveTextContent(
                'STOKE_GIT_AUTO_PUSH',
            );
            expect(mockToastWarning).toHaveBeenCalled();
            expect(mockReload).toHaveBeenCalled();
        });
    });

    it('runs Test connection diagnostics and surfaces Precognition validation errors on blur', async () => {
        mockPageProps = {
            ...baseSharedProps(),
            ...sampleSettingsGitPayload(),
        };

        const fetchMock = vi.fn().mockResolvedValueOnce({
            ok: true,
            status: 200,
            json: async () => ({
                ok: true,
                result: {
                    ok: true,
                    remote: 'origin',
                    remoteUrl: 'https://github.com/reachweb/fieldnotes-journal.git',
                    protocol: 'https',
                    authMethod: 'github_app',
                    branchExistsOnRemote: true,
                    github: {
                        fullName: 'reachweb/fieldnotes-journal',
                        defaultBranch: 'main',
                        private: true,
                        canPush: true,
                        htmlUrl: 'https://github.com/reachweb/fieldnotes-journal',
                    },
                    message: 'Push access verified.',
                },
                message: 'Push access verified.',
            }),
        });
        vi.stubGlobal('fetch', fetchMock);

        renderWithProviders(<SettingsGitPage />);

        const testBtn = screen.getByTestId('btn-test-git-connection');
        expect(testBtn).toBeEnabled();
        fireEvent.click(testBtn);

        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledWith(
                '/cp/git/test-connection',
                expect.objectContaining({ method: 'POST' }),
            );
            expect(screen.getByTestId('git-connection-status')).toHaveTextContent(
                'Connected to reachweb/fieldnotes-journal',
            );
            expect(screen.getByTestId('git-connection-status')).toHaveTextContent(
                'Push access verified.',
            );
        });

        // Precognition blur error on branch field
        fetchMock.mockResolvedValueOnce({
            ok: false,
            status: 422,
            headers: new Headers(),
            json: async () => ({
                errors: { branch: ['Branch name contains invalid characters.'] },
            }),
        });

        const branchInput = screen.getByTestId('input-git-branch');
        fireEvent.change(branchInput, { target: { value: '../bad' } });
        fireEvent.blur(branchInput);

        await waitFor(() => {
            expect(
                screen.getByText('Branch name contains invalid characters.'),
            ).toBeInTheDocument();
        });

        // Expand collapsible advanced & GHES drawers
        fireEvent.click(screen.getByTestId('toggle-git-advanced'));
        expect(screen.getByTestId('switch-git-queue-enabled')).toBeInTheDocument();
        expect(screen.getByTestId('switch-git-in-process')).toBeInTheDocument();

        fireEvent.click(screen.getByTestId('toggle-git-enterprise'));
        expect(screen.getByText(/GitHub API base URL \(read-only\)/i)).toBeInTheDocument();
        expect(screen.queryByTestId('input-git-api-base-url')).not.toBeInTheDocument();
    });

    it('submits only changed fields on Save and sends -1 for blank dispatchDelaySeconds', async () => {
        mockPageProps = {
            ...baseSharedProps(),
            ...sampleSettingsGitPayload(),
        };

        const fetchMock = vi.fn().mockResolvedValue({
            ok: true,
            status: 200,
            json: async () => ({
                ok: true,
                gitSettings: samplePushConfig({ commitCiSkip: true }),
                envOverrides: [],
                message: 'Git settings saved.',
            }),
        });
        vi.stubGlobal('fetch', fetchMock);

        renderWithProviders(<SettingsGitPage />);

        // Toggle only `commitCiSkip` and save — untouched fields must be omitted from the PUT body.
        fireEvent.click(screen.getByTestId('switch-git-skip-ci'));
        fireEvent.click(screen.getByTestId('settings-git-save-btn'));

        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledTimes(1);
        });
        const [, init] = fetchMock.mock.calls[0] as [string, RequestInit];
        const parsedBody = JSON.parse(String(init.body)) as Record<string, unknown>;
        expect(parsedBody).toEqual({ commitCiSkip: true });

        // Blank `dispatchDelaySeconds` must send `-1` (so server returns 422), never silently `60`.
        fetchMock.mockClear();
        fetchMock.mockResolvedValueOnce({
            ok: false,
            status: 422,
            json: async () => ({
                ok: false,
                errors: { dispatchDelaySeconds: ['Queue dispatch delay must be between 0 and 3600 seconds.'] },
            }),
        });
        const delayInput = screen.getByTestId('input-git-debounce');
        fireEvent.change(delayInput, { target: { value: '' } });
        fireEvent.click(screen.getByTestId('settings-git-save-btn'));

        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledTimes(1);
        });
        const [, delayInit] = fetchMock.mock.calls[0] as [string, RequestInit];
        const delayBody = JSON.parse(String(delayInit.body)) as Record<string, unknown>;
        expect(delayBody).toEqual({ commitCiSkip: true, dispatchDelaySeconds: -1 });
    });
});

// ===========================================================================
// 3. StudioLayout & SettingsNavRail Git Indicators (`T9.6`)
// ===========================================================================

describe('StudioLayout & SettingsNavRail Git status integration (T9.6)', () => {
    it('shows crimson conflict indicator in StudioLayout rail and footer even when ahead > 0', () => {
        mockPageProps = baseSharedProps({
            ahead: 3,
            hasConflict: true,
            syncing: false,
            syncedLabel: 'conflict',
        });

        renderWithProviders(
            <StudioLayout activeSection="git" breadcrumbs={[{ label: 'Git' }]}>
                <div>Body</div>
            </StudioLayout>,
        );

        expect(screen.getByTestId('rail-git-dot').className).toContain('bg-danger');
        expect(screen.getByTestId('rail-git-status')).toHaveTextContent('main · conflict');
        expect(screen.getByText('conflict')).toBeInTheDocument();
    });

    it('shows pulsing indigo indicator in StudioLayout rail and footer even when ahead > 0', () => {
        mockPageProps = baseSharedProps({
            ahead: 2,
            hasConflict: false,
            syncing: true,
            syncedLabel: 'syncing…',
        });

        renderWithProviders(
            <StudioLayout activeSection="git" breadcrumbs={[{ label: 'Git' }]}>
                <div>Body</div>
            </StudioLayout>,
        );

        expect(screen.getByTestId('rail-git-dot').className).toContain('bg-scheduled');
        expect(screen.getByTestId('rail-git-status')).toHaveTextContent('main · syncing…');
        expect(screen.getByText('syncing')).toBeInTheDocument();
    });

    it('renders Git link under Developers in both desktop and mobile SettingsNavRail', () => {
        render(
            <>
                <SettingsDesktopNavRail
                    activeKey="general"
                    settingsUrl="/cp/settings"
                    aiSettingsUrl="/cp/settings/ai"
                    tokensUrl="/cp/settings/tokens"
                    gitSettingsUrl="/cp/settings/git"
                />
                <SettingsMobileNavBar
                    activeKey="general"
                    settingsUrl="/cp/settings"
                    aiSettingsUrl="/cp/settings/ai"
                    tokensUrl="/cp/settings/tokens"
                    gitSettingsUrl="/cp/settings/git"
                />
            </>,
        );

        const gitLinks = screen.getAllByRole('link', { name: 'Git' });
        expect(gitLinks).toHaveLength(2);
        for (const link of gitLinks) {
            expect(link).toHaveAttribute('href', '/cp/settings/git');
        }
    });
});

// ===========================================================================
// 4. GitHub API Transport Settings & Stateless `/cp/git` Mode (`T12.10`)
// ===========================================================================

describe('GitHub API transport settings & stateless Git page (T12.10)', () => {
    it('configures transport & repository in Settings/Git and disables SSH deploy key in github_api mode', async () => {
        const fetchMock = vi.fn().mockResolvedValue({
            ok: true,
            status: 200,
            json: async () => ({
                ok: true,
                gitSettings: samplePushConfig({
                    transport: 'github_api',
                    resolvedTransport: 'github_api',
                    repository: 'acme/fieldnotes',
                    authMethod: 'github_app',
                }),
                envOverrides: [],
                message: 'Git settings saved and reloaded.',
            }),
        });
        vi.stubGlobal('fetch', fetchMock);

        mockPageProps = {
            ...baseSharedProps(),
            ...sampleSettingsGitPayload({
                gitSettings: samplePushConfig({
                    transport: 'local_cli',
                    resolvedTransport: 'local_cli',
                    repository: null,
                    authMethod: 'ssh_deploy_key',
                }),
            }),
        };

        renderWithProviders(<SettingsGitPage />);

        // In `local_cli` mode, repository input is hidden.
        expect(screen.queryByTestId('input-git-repository')).not.toBeInTheDocument();

        // Switch transport to `github_api`: repository input appears, SSH option is disabled,
        // and authMethod automatically moves away from `ssh_deploy_key`.
        fireEvent.change(screen.getByTestId('select-git-transport'), {
            target: { value: 'github_api' },
        });
        const repoInput = screen.getByTestId('input-git-repository');
        expect(repoInput).toBeInTheDocument();
        expect(screen.getByTestId('select-git-auth-method')).toHaveValue('github_app');
        const sshOption = screen.getByRole('option', {
            name: /SSH deploy key/i,
        }) as HTMLOptionElement;
        expect(sshOption.disabled).toBe(true);

        // Expand advanced section and confirm `stoke serve --worker` recommendation copy.
        fireEvent.click(screen.getByTestId('toggle-git-advanced'));
        expect(screen.getByText(/stoke serve --worker/i)).toBeInTheDocument();

        fireEvent.change(repoInput, { target: { value: 'acme/fieldnotes' } });
        fireEvent.click(screen.getByTestId('settings-git-save-btn'));

        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledTimes(1);
        });
        const [url, init] = fetchMock.mock.calls[0] as [string, RequestInit];
        expect(url).toBe('/cp/settings/git');
        expect(init.method).toBe('PUT');
        const sent = JSON.parse(String(init.body)) as Record<string, unknown>;
        expect(sent).toMatchObject({
            transport: 'github_api',
            repository: 'acme/fieldnotes',
            authMethod: 'github_app',
        });
    });

    it('enables Test connection in Settings/Git when resolvedTransport is github_api without .git', () => {
        mockPageProps = {
            ...baseSharedProps({ isRepo: false }),
            ...sampleSettingsGitPayload({
                gitSettings: samplePushConfig({
                    transport: 'github_api',
                    resolvedTransport: 'github_api',
                    repository: 'acme/fieldnotes',
                    authMethod: 'pat',
                    authReady: true,
                }),
                remote: null,
                remotes: [],
                summary: {
                    isRepo: false,
                    enabled: true,
                    autoCommit: true,
                    transport: 'github_api',
                    resolvedTransport: 'github_api',
                    repository: 'acme/fieldnotes',
                    branch: 'main',
                    detached: false,
                    unborn: false,
                    ahead: 0,
                    behind: 0,
                    hasUpstream: true,
                    changedCount: 0,
                    lastCommitAt: null,
                    lastCommitRelative: null,
                    lastCommitAuthor: null,
                    syncedLabel: 'GitHub API',
                },
            }),
        };

        renderWithProviders(<SettingsGitPage />);

        expect(screen.getByTestId('git-connection-status')).toHaveTextContent(
            'GitHub API → acme/fieldnotes',
        );
        expect(screen.getByTestId('btn-test-git-connection')).not.toBeDisabled();
    });

    it('renders GitHub API badge, pending SQL queue, and Sync now in /cp/git instead of Not a Git repository', async () => {
        const fetchMock = vi.fn().mockResolvedValue({
            ok: true,
            status: 200,
            json: async () => ({
                ok: true,
                message: 'Pushed commits to remote.',
            }),
        });
        vi.stubGlobal('fetch', fetchMock);

        mockPageProps = {
            ...baseSharedProps({ isRepo: false }),
            ...sampleGitIndexPayload({
                summary: {
                    isRepo: false,
                    enabled: true,
                    autoCommit: true,
                    transport: 'github_api',
                    resolvedTransport: 'github_api',
                    repository: 'acme/fieldnotes',
                    branch: 'main',
                    detached: false,
                    unborn: false,
                    ahead: 2,
                    behind: 0,
                    hasUpstream: true,
                    changedCount: 2,
                    lastCommitAt: null,
                    lastCommitRelative: null,
                    lastCommitAuthor: null,
                    syncedLabel: '2 pending (GitHub API)',
                },
                remote: null,
                remotes: [],
                pushConfig: samplePushConfig({
                    transport: 'github_api',
                    resolvedTransport: 'github_api',
                    repository: 'acme/fieldnotes',
                    authReady: true,
                }),
                changes: [
                    {
                        path: 'content/collections/articles/hello.md',
                        dirPath: 'content/collections/articles/',
                        fileName: 'hello.md',
                        status: 'added',
                        statusCode: 'A',
                        category: 'content',
                        categoryLabel: 'Content',
                        staged: false,
                        unstaged: true,
                        additions: 0,
                        deletions: 0,
                        isBinary: false,
                        byMcp: true,
                        mcpActor: 'Claude Studio',
                    },
                    {
                        path: 'content/collections/articles/old.md',
                        dirPath: 'content/collections/articles/',
                        fileName: 'old.md',
                        status: 'deleted',
                        statusCode: 'D',
                        category: 'content',
                        categoryLabel: 'Content',
                        staged: false,
                        unstaged: true,
                        additions: 0,
                        deletions: 0,
                        isBinary: false,
                        byMcp: false,
                        mcpActor: null,
                    },
                ],
                pendingMutationsCount: 2,
                initialDiff: null,
            }),
        };

        renderWithProviders(<GitIndexPage />);

        expect(screen.queryByTestId('git-not-repo-state')).not.toBeInTheDocument();
        expect(screen.getByTestId('git-transport-badge')).toHaveTextContent(
            'GitHub API · acme/fieldnotes',
        );
        expect(screen.getByTestId('git-api-pending-card')).toHaveTextContent(
            'content/collections/articles/hello.md',
        );
        expect(screen.getByTestId('git-api-pending-card')).toHaveTextContent('Delete');
        expect(screen.getByTestId('git-sync-activity-card')).toBeInTheDocument();
        expect(screen.queryByTestId('git-fetch-btn')).not.toBeInTheDocument();

        fireEvent.click(screen.getByTestId('git-api-sync-now-btn'));
        await waitFor(() => {
            expect(fetchMock).toHaveBeenCalledTimes(1);
        });
        expect(fetchMock.mock.calls[0]?.[0]).toBe('/cp/git/push');
    });

    it('hides Sync now in github_api mode without canCommit and exposes Git settings when not a repo', () => {
        // 1. User with `canPush` but NOT `canCommit` cannot trigger Sync now in `github_api` mode (#46).
        mockPageProps = {
            ...baseSharedProps({ isRepo: false }),
            ...sampleGitIndexPayload({
                canCommit: false,
                canPush: true,
                summary: {
                    isRepo: false,
                    enabled: true,
                    autoCommit: true,
                    transport: 'github_api',
                    resolvedTransport: 'github_api',
                    repository: 'acme/fieldnotes',
                    branch: 'main',
                    detached: false,
                    unborn: false,
                    ahead: 1,
                    behind: 0,
                    hasUpstream: true,
                    changedCount: 1,
                    lastCommitAt: null,
                    lastCommitRelative: null,
                    lastCommitAuthor: null,
                    syncedLabel: '1 pending (GitHub API)',
                },
                remote: null,
                remotes: [],
                pushConfig: samplePushConfig({
                    transport: 'github_api',
                    resolvedTransport: 'github_api',
                    repository: 'acme/fieldnotes',
                    authReady: true,
                }),
                pendingMutationsCount: 1,
            }),
        };
        const { unmount } = renderWithProviders(<GitIndexPage />);
        expect(screen.queryByTestId('git-api-sync-now-btn')).not.toBeInTheDocument();
        unmount();

        // 2. Non-repo workspace with `canManageGit` shows a direct link to `/cp/settings/git` (#48).
        mockPageProps = {
            ...baseSharedProps({ isRepo: false }),
            ...sampleGitIndexPayload({
                canManageGit: true,
                summary: {
                    isRepo: false,
                    enabled: true,
                    autoCommit: false,
                    transport: 'auto',
                    resolvedTransport: 'local_cli',
                    repository: null,
                    branch: 'main',
                    detached: false,
                    unborn: false,
                    ahead: 0,
                    behind: 0,
                    hasUpstream: false,
                    changedCount: 0,
                    lastCommitAt: null,
                    lastCommitRelative: null,
                    lastCommitAuthor: null,
                    syncedLabel: 'Not a Git repo',
                },
                remote: null,
                remotes: [],
                pushConfig: samplePushConfig({
                    transport: 'auto',
                    resolvedTransport: 'local_cli',
                    repository: null,
                }),
                changes: [],
            }),
        };
        renderWithProviders(<GitIndexPage />);
        expect(screen.getByTestId('git-not-repo-state')).toBeInTheDocument();
        expect(screen.getAllByRole('link', { name: /Git settings/i }).length).toBeGreaterThan(0);
    });

    it('disables SSH deploy key in Settings/Git when transport is auto without .git and repository is entered', () => {
        mockPageProps = {
            ...baseSharedProps({ isRepo: false }),
            ...sampleSettingsGitPayload({
                gitSettings: samplePushConfig({
                    transport: 'auto',
                    resolvedTransport: 'local_cli',
                    repository: '',
                    authMethod: 'ssh_deploy_key',
                }),
                summary: {
                    isRepo: false,
                    enabled: true,
                    autoCommit: true,
                    transport: 'auto',
                    resolvedTransport: 'local_cli',
                    repository: null,
                    branch: 'main',
                    detached: false,
                    unborn: false,
                    ahead: 0,
                    behind: 0,
                    hasUpstream: false,
                    changedCount: 0,
                    lastCommitAt: null,
                    lastCommitRelative: null,
                    lastCommitAuthor: null,
                    syncedLabel: 'Not a Git repo',
                },
            }),
        };
        renderWithProviders(<SettingsGitPage />);
        const repoInput = screen.getByTestId('input-git-repository');
        fireEvent.change(repoInput, { target: { value: 'acme/fieldnotes' } });
        const sshOption = screen.getByRole('option', {
            name: /SSH deploy key/i,
        }) as HTMLOptionElement;
        expect(sshOption.disabled).toBe(true);
    });
});
