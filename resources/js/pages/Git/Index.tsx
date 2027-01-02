import * as React from 'react';
import { Deferred, Head, Link, router, usePage } from '@inertiajs/react';
import {
    AlertCircle,
    AlertTriangle,
    ArrowDown,
    ArrowUp,
    ArrowUpFromLine,
    CheckCircle2,
    ChevronDown,
    Clock,
    Columns2,
    FileCode2,
    GitBranch,
    GitCommitHorizontal,
    GitPullRequest,
    Globe2,
    Loader2,
    RefreshCw,
    Rows3,
    Settings,
    Timer,
} from 'lucide-react';
import { AiIcon } from '@/components/icons/AiIcon';
import { GitHubIcon } from '@/components/icons/GitHubIcon';
import { toast } from 'sonner';
import { Button } from '@/components/ui/button';
import { Checkbox } from '@/components/ui/checkbox';
import {
    DropdownMenu,
    DropdownMenuContent,
    DropdownMenuItem,
    DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import { Kbd } from '@/components/ui/kbd';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { StudioLayout } from '@/layouts/StudioLayout';
import { buildJsonHeaders, cpFetch } from '@/lib/csrf';
import { cn } from '@/lib/utils';
import type {
    DiffHunkDto,
    DiffLineDto,
    FileDiffDto,
    GitActiveConflictDto,
    GitChangedFileDto,
    GitCommitRowDto,
    GitCommitterDto,
    GitIndexPayload,
    GitPushConfigDto,
    GitRemoteInfo,
    GitSummaryDto,
    GitSyncRunRowDto,
    GitWorkerHealth,
} from '@/types/git';
import type { SharedPageProps } from '@/types/inertia';

export type {
    DiffHunkDto,
    DiffLineDto,
    FileDiffDto,
    GitActiveConflictDto,
    GitChangedFileDto,
    GitCommitRowDto,
    GitCommitterDto,
    GitIndexPayload,
    GitPushConfigDto,
    GitRemoteInfo,
    GitSummaryDto,
    GitSyncRunRowDto,
    GitWorkerHealth,
};

type GitPageProps = SharedPageProps & GitIndexPayload;
type DiffLayoutMode = 'unified' | 'split';

interface SplitRow {
    left: DiffLineDto | null;
    right: DiffLineDto | null;
}

const CATEGORY_ORDER = ['content', 'media', 'blueprints', 'fieldsets', 'blocks', 'templates', 'config'];

function statusBadgeTone(code: string): string {
    switch (code.toUpperCase()) {
        case 'A':
            return 'bg-published-soft text-published border-published/20';
        case 'D':
            return 'bg-danger-soft text-danger border-danger-border';
        case 'R':
            return 'bg-scheduled-soft text-scheduled border-scheduled/25';
        default:
            return 'bg-warning-soft text-draft border-warning-border';
    }
}

function formatCompactDir(dirPath: string): string {
    if (!dirPath) return '';
    const segments = dirPath.split('/').filter(Boolean);
    if (segments.length <= 2) {
        return dirPath;
    }
    return `…/${segments.slice(-1)[0]}/`;
}

function safeExternalHttpUrl(raw: string | null | undefined): string | null {
    if (!raw) return null;
    const trimmed = raw.trim();
    if (/^https?:\/\//i.test(trimmed)) {
        return trimmed;
    }
    return null;
}

function formatRemoteLabel(remote: GitRemoteInfo): string {
    if (remote.githubRepo) {
        return `${remote.name} · ${remote.githubRepo.owner}/${remote.githubRepo.repo}`;
    }
    if (remote.host && remote.path) {
        const cleanedPath = remote.path.replace(/^\/+/, '').replace(/\.git$/i, '');
        return `${remote.name} · ${remote.host}/${cleanedPath}`;
    }
    return `${remote.name} · ${remote.host || remote.url}`;
}

function formatSyncTrigger(trigger: string, mode: string): string {
    switch (trigger) {
        case 'auto_debounced':
            if (mode === 'commit_only') return 'Auto-commit';
            if (mode === 'pull_request') return 'Auto PR sync';
            return 'Auto-sync';
        case 'manual':
            if (mode === 'pull_request') return 'Pull request';
            if (mode === 'commit_and_push') return 'Commit & push';
            if (mode === 'commit_only') return 'Manual commit';
            return 'Manual push';
        case 'cli':
            return 'CLI sync';
        case 'scheduled':
            return 'Scheduled';
        default:
            if (mode === 'pull_request') return 'Pull request';
            return trigger.replace(/_/g, ' ');
    }
}

function buildSplitRows(lines: readonly DiffLineDto[]): SplitRow[] {
    const rows: SplitRow[] = [];
    let i = 0;
    while (i < lines.length) {
        const line = lines[i];
        if (line.kind === 'context') {
            rows.push({ left: line, right: line });
            i += 1;
            continue;
        }
        const removed: DiffLineDto[] = [];
        const added: DiffLineDto[] = [];
        while (i < lines.length && lines[i].kind === 'removed') {
            removed.push(lines[i]);
            i += 1;
        }
        while (i < lines.length && lines[i].kind === 'added') {
            added.push(lines[i]);
            i += 1;
        }
        const maxLen = Math.max(removed.length, added.length);
        for (let idx = 0; idx < maxLen; idx += 1) {
            rows.push({
                left: removed[idx] ?? null,
                right: added[idx] ?? null,
            });
        }
    }
    return rows;
}

function DiffSkeleton() {
    return (
        <div className="space-y-2.5 p-5" data-testid="git-diff-loading">
            <div className="h-4 w-48 animate-pulse rounded-xs bg-subtle" />
            <div className="h-3.5 w-full animate-pulse rounded-xs bg-subtle/80" />
            <div className="h-3.5 w-5/6 animate-pulse rounded-xs bg-subtle/80" />
            <div className="h-3.5 w-4/5 animate-pulse rounded-xs bg-subtle/80" />
            <div className="h-3.5 w-3/4 animate-pulse rounded-xs bg-subtle/80" />
        </div>
    );
}

function CommitsSkeleton() {
    return (
        <div className="divide-y divide-border-row" data-testid="git-commits-loading">
            {[0, 1, 2].map((i) => (
                <div key={i} className="flex items-center justify-between gap-4 px-5 py-3">
                    <div className="flex items-center gap-3">
                        <div className="h-3.5 w-16 animate-pulse rounded-xs bg-subtle" />
                        <div className="h-3.5 w-64 animate-pulse rounded-xs bg-subtle" />
                    </div>
                    <div className="h-3.5 w-24 animate-pulse rounded-xs bg-subtle" />
                </div>
            ))}
        </div>
    );
}

function SyncRunsSkeleton() {
    return (
        <div className="divide-y divide-border-row" data-testid="git-sync-runs-loading">
            {[0, 1, 2].map((i) => (
                <div key={i} className="flex items-center justify-between gap-4 px-5 py-2.5">
                    <div className="flex items-center gap-3">
                        <div className="h-5 w-20 animate-pulse rounded-sm bg-subtle" />
                        <div className="h-3.5 w-28 animate-pulse rounded-xs bg-subtle" />
                        <div className="h-3.5 w-40 animate-pulse rounded-xs bg-subtle" />
                    </div>
                    <div className="h-3.5 w-16 animate-pulse rounded-xs bg-subtle" />
                </div>
            ))}
        </div>
    );
}

function SyncStatusChip({ run }: { run: GitSyncRunRowDto }) {
    const safePrUrl = safeExternalHttpUrl(run.prUrl);

    if (run.status === 'pr_opened') {
        const prLabel = run.prNumber ? `PR #${run.prNumber} open` : 'PR open';
        return (
            <span className="inline-flex h-6 items-center gap-1.5 rounded-sm border border-scheduled/25 bg-scheduled-soft px-2 text-[12px] font-medium text-scheduled">
                <GitPullRequest className="h-3 w-3 shrink-0" strokeWidth={1.75} aria-hidden="true" />
                {safePrUrl ? (
                    <a
                        href={safePrUrl}
                        target="_blank"
                        rel="noopener noreferrer"
                        className="text-ink underline decoration-signal-strong underline-offset-2 hover:text-ink"
                    >
                        {prLabel}
                    </a>
                ) : (
                    <span>{prLabel}</span>
                )}
            </span>
        );
    }

    if (run.status === 'queued') {
        return (
            <span className="inline-flex h-6 items-center gap-1.5 rounded-sm border border-scheduled/25 bg-scheduled-soft px-2 text-[12px] font-medium text-scheduled">
                <Clock className="h-3 w-3 shrink-0" strokeWidth={1.75} aria-hidden="true" />
                <span>Queued</span>
            </span>
        );
    }

    if (run.status === 'running') {
        return (
            <span className="inline-flex h-6 items-center gap-1.5 rounded-sm border border-scheduled/25 bg-scheduled-soft px-2 text-[12px] font-medium text-scheduled">
                <Loader2 className="h-3 w-3 shrink-0 animate-spin" strokeWidth={1.75} aria-hidden="true" />
                <span>Syncing</span>
            </span>
        );
    }

    if (run.status === 'conflict') {
        return (
            <span className="inline-flex h-6 items-center gap-1.5 rounded-sm border border-danger-border bg-danger-soft px-2 text-[12px] font-medium text-danger">
                <AlertTriangle className="h-3 w-3 shrink-0" strokeWidth={1.75} aria-hidden="true" />
                <span>Conflict</span>
            </span>
        );
    }

    if (run.status === 'failed') {
        return (
            <span className="inline-flex h-6 items-center gap-1.5 rounded-sm border border-danger-border bg-danger-soft px-2 text-[12px] font-medium text-danger">
                <AlertCircle className="h-3 w-3 shrink-0" strokeWidth={1.75} aria-hidden="true" />
                <span>Failed</span>
            </span>
        );
    }

    const okLabel =
        run.status === 'up_to_date'
            ? 'Up to date'
            : run.status === 'committed'
              ? 'Committed'
              : 'Pushed';

    return (
        <span className="inline-flex h-6 items-center gap-1.5 rounded-sm border border-published/25 bg-published-soft px-2 text-[12px] font-medium text-published">
            <CheckCircle2 className="h-3 w-3 shrink-0" strokeWidth={1.75} aria-hidden="true" />
            <span>{okLabel}</span>
        </span>
    );
}

/**
 * Control Panel Git Status, Diff, Safe Commit, GitHub Push, Live Sync Activity & Conflict
 * Recovery Workspace (`T5.6`, `T9.6`; Paraframe `frame:up1fxjped7`, `frame:90bfqweucb`,
 * `frame:sd4lldpdzn`).
 *
 * Uses pure-Rust `gix` reads and hardened non-interactive `git` CLI commits/pushes scoped strictly
 * to allowlisted flat-file directories. Heavy initial diff, commit history, and sync activity
 * use Inertia deferred/live props backed by Reverb `private-cp.git`.
 */
export default function GitIndexPage() {
    const props = usePage<GitPageProps>().props;
    const {
        summary,
        changes,
        initialDiff,
        commits,
        suggestedCommitMessage,
        committer,
        canCommit,
        canPush = false,
        canManageGit = false,
        remote = null,
        pushConfig,
        workerHealth,
        pendingMutationsCount = 0,
        activeConflict = null,
        syncRuns,
        commitUrl,
        diffUrl,
        pushUrl,
        fetchUrl,
        gitSettingsUrl,
    } = props;

    const cpPrefix = props.brand?.cpPrefix?.replace(/\/+$/, '') || '/cp';

    const [selectedPaths, setSelectedPaths] = React.useState<string[]>(() =>
        changes.map((c) => c.path),
    );
    const [activePath, setActivePath] = React.useState<string | null>(
        () => changes[0]?.path ?? null,
    );
    const [diffMode, setDiffMode] = React.useState<DiffLayoutMode>('unified');
    const [commitSummary, setCommitSummary] = React.useState<string>(suggestedCommitMessage);
    const [commitDescription, setCommitDescription] = React.useState<string>('');
    const [pushAfterCommit, setPushAfterCommit] = React.useState(false);

    const [committing, setCommitting] = React.useState(false);
    const [refreshing, setRefreshing] = React.useState(false);
    const [fetching, setFetching] = React.useState(false);
    const [pushing, setPushing] = React.useState(false);
    const [recoveringPr, setRecoveringPr] = React.useState(false);
    const [retryingRunId, setRetryingRunId] = React.useState<string | null>(null);
    const [commitError, setCommitError] = React.useState<string | null>(null);

    const [diffCache, setDiffCache] = React.useState<Record<string, FileDiffDto>>(() =>
        initialDiff ? { [initialDiff.path]: initialDiff } : {},
    );
    const [diffLoadingPath, setDiffLoadingPath] = React.useState<string | null>(null);
    const [diffError, setDiffError] = React.useState<string | null>(null);
    const mountedRef = React.useRef(true);

    React.useEffect(() => {
        mountedRef.current = true;
        return () => {
            mountedRef.current = false;
        };
    }, []);

    // Sync selection and initial commit summary whenever server changes refresh.
    const changesSignature = React.useMemo(
        () => changes.map((c) => `${c.path}:${c.statusCode}:${c.additions}:${c.deletions}`).join('|'),
        [changes],
    );

    // Track which `changesSignature` the non-live `initialDiff` prop belongs to so a Reverb
    // live partial reload (which refreshes `changes` without refreshing `initialDiff`) never
    // re-poisons `diffCache` or `activeDiff` with a stale diff.
    const initialDiffMetaRef = React.useRef<{
        diff: FileDiffDto | null | undefined;
        signature: string;
    }>({ diff: initialDiff, signature: changesSignature });
    if (initialDiff !== initialDiffMetaRef.current.diff) {
        initialDiffMetaRef.current = { diff: initialDiff, signature: changesSignature };
    }
    const freshInitialDiff =
        initialDiffMetaRef.current.signature === changesSignature ? initialDiff : null;

    React.useEffect(() => {
        const nextPaths = changes.map((c) => c.path);
        setSelectedPaths(nextPaths);
        setActivePath((prev) =>
            prev && nextPaths.includes(prev) ? prev : (nextPaths[0] ?? null),
        );
        setDiffCache(freshInitialDiff ? { [freshInitialDiff.path]: freshInitialDiff } : {});
        setDiffError(null);
        setCommitSummary((prev) => (prev.trim().length === 0 ? suggestedCommitMessage : prev));
    }, [changesSignature, suggestedCommitMessage]); // eslint-disable-line react-hooks/exhaustive-deps

    // Hydrate cache when deferred `initialDiff` arrives for the current changes snapshot.
    React.useEffect(() => {
        if (freshInitialDiff) {
            setDiffCache((prev) => ({ ...prev, [freshInitialDiff.path]: freshInitialDiff }));
        }
    }, [freshInitialDiff]);

    const firstChangePath = changes[0]?.path ?? null;
    const hasCachedActiveDiff = Boolean(activePath && diffCache[activePath]);

    // On-demand diff fetch when selecting any file whose diff is not yet cached.
    React.useEffect(() => {
        if (!summary.isRepo || !activePath) {
            return;
        }
        if (hasCachedActiveDiff) {
            setDiffError(null);
            return;
        }
        // Let Inertia's deferred `initialDiff` hydrate the first file on initial load only.
        if (activePath === firstChangePath && freshInitialDiff === undefined) {
            return;
        }

        const controller = new AbortController();
        setDiffLoadingPath(activePath);
        setDiffError(null);

        const targetUrl = `${diffUrl}?path=${encodeURIComponent(activePath)}`;
        fetch(targetUrl, {
            method: 'GET',
            credentials: 'same-origin',
            headers: { Accept: 'application/json' },
            signal: controller.signal,
        })
            .then(async (resp) => {
                const body = (await resp.json().catch(() => ({}))) as {
                    ok?: boolean;
                    diff?: FileDiffDto;
                    message?: string;
                };
                if (!resp.ok || !body.diff) {
                    throw new Error(body.message || `Unable to load diff (${resp.status}).`);
                }
                setDiffCache((prev) => ({ ...prev, [activePath]: body.diff! }));
            })
            .catch((err: unknown) => {
                if (controller.signal.aborted) return;
                const msg = err instanceof Error ? err.message : 'Unable to load file diff.';
                setDiffError(msg);
            })
            .finally(() => {
                if (!controller.signal.aborted) {
                    setDiffLoadingPath((curr) => (curr === activePath ? null : curr));
                }
            });

        return () => controller.abort();
    }, [activePath, diffUrl, firstChangePath, freshInitialDiff, hasCachedActiveDiff, summary.isRepo]);

    const groupedChanges = React.useMemo(() => {
        const buckets = new Map<string, { label: string; items: GitChangedFileDto[] }>();
        for (const file of changes) {
            const existing = buckets.get(file.category);
            if (existing) {
                existing.items.push(file);
            } else {
                buckets.set(file.category, { label: file.categoryLabel, items: [file] });
            }
        }
        return Array.from(buckets.entries())
            .sort(([a], [b]) => {
                const ia = CATEGORY_ORDER.indexOf(a);
                const ib = CATEGORY_ORDER.indexOf(b);
                return (ia === -1 ? 99 : ia) - (ib === -1 ? 99 : ib);
            })
            .map(([category, group]) => ({ category, ...group }));
    }, [changes]);

    const selectedSet = React.useMemo(() => new Set(selectedPaths), [selectedPaths]);
    const allSelected = changes.length > 0 && selectedPaths.length === changes.length;

    const togglePath = (path: string) => {
        setCommitError(null);
        setSelectedPaths((prev) =>
            prev.includes(path) ? prev.filter((p) => p !== path) : [...prev, path],
        );
    };

    const toggleAllPaths = () => {
        setCommitError(null);
        if (allSelected) {
            setSelectedPaths([]);
        } else {
            setSelectedPaths(changes.map((c) => c.path));
        }
    };

    const activeFile = React.useMemo(
        () => changes.find((c) => c.path === activePath) ?? null,
        [activePath, changes],
    );

    const activeDiff: FileDiffDto | null =
        (activePath ? diffCache[activePath] : null) ??
        (activePath && freshInitialDiff?.path === activePath ? freshInitialDiff : null);

    const isGithubApi =
        summary.resolvedTransport === 'github_api' ||
        pushConfig?.resolvedTransport === 'github_api';
    const isGitActive = summary.isRepo || isGithubApi;
    const apiRepository = summary.repository || pushConfig?.repository || null;
    const hasRemote = Boolean(remote) || (isGithubApi && Boolean(apiRepository));
    const authReady = pushConfig ? pushConfig.authReady : true;
    const isPullRequestMode = pushConfig?.pushMode === 'pull_request';
    const remoteName = isGithubApi
        ? apiRepository || 'GitHub API'
        : remote?.name || pushConfig?.remote || 'origin';
    const canShowRemoteActions =
        isGitActive && canPush && (!isGithubApi || canCommit) && hasRemote && Boolean(pushUrl);

    const canSubmitCommit =
        summary.isRepo &&
        !isGithubApi &&
        canCommit &&
        !committing &&
        selectedPaths.length > 0 &&
        commitSummary.trim().length > 0;

    const canPushNow =
        canShowRemoteActions &&
        authReady &&
        !pushing &&
        !committing &&
        !fetching &&
        (isGithubApi
            ? pendingMutationsCount > 0 || changes.length > 0 || isPullRequestMode
            : !summary.unborn &&
              (summary.ahead > 0 || !summary.hasUpstream || isPullRequestMode));

    const handleRefresh = () => {
        if (refreshing) return;
        setRefreshing(true);
        router.reload({
            onFinish: () => setRefreshing(false),
        });
    };

    const handleFetch = React.useCallback(async () => {
        if (!fetchUrl || fetching) return;
        setFetching(true);
        try {
            const resp = await cpFetch(
                fetchUrl,
                {
                    method: 'POST',
                    credentials: 'same-origin',
                    headers: buildJsonHeaders(),
                    body: JSON.stringify({}),
                },
                { cpPrefix },
            );
            if (!mountedRef.current) return;
            const body = (await resp.json().catch(() => ({}))) as {
                ok?: boolean;
                message?: string;
            };
            if (!mountedRef.current) return;
            if (!resp.ok || !body.ok) {
                toast.error(body.message || `Fetch failed (HTTP ${resp.status}).`);
                return;
            }
            toast.success(body.message || `Fetched ${remoteName}.`);
            router.reload();
        } catch {
            if (mountedRef.current) {
                toast.error('Network error while fetching remote.');
            }
        } finally {
            if (mountedRef.current) {
                setFetching(false);
            }
        }
    }, [cpPrefix, fetchUrl, fetching, remoteName]);

    const handlePush = React.useCallback(async () => {
        if (!pushUrl || pushing) return;
        setPushing(true);
        try {
            // Always send `push_only` (never `pull_request`): in `pull_request` push mode, the
            // backend still pushes to `pr_branch` and opens/updates the PR without requiring
            // `git.commit` or unexpectedly committing queued `git_pending_mutations`.
            const resp = await cpFetch(
                pushUrl,
                {
                    method: 'POST',
                    credentials: 'same-origin',
                    headers: buildJsonHeaders(),
                    body: JSON.stringify({ mode: 'push_only' }),
                },
                { cpPrefix },
            );
            if (!mountedRef.current) return;
            const body = (await resp.json().catch(() => ({}))) as {
                ok?: boolean;
                message?: string;
                queued?: boolean;
            };
            if (!mountedRef.current) return;
            if (!resp.ok || !body.ok) {
                toast.error(body.message || `Push failed (HTTP ${resp.status}).`);
                router.reload();
                return;
            }
            toast.success(body.message || 'Pushed commits to remote.');
            router.reload();
        } catch {
            if (mountedRef.current) {
                toast.error('Network error while pushing commits.');
            }
        } finally {
            if (mountedRef.current) {
                setPushing(false);
            }
        }
    }, [cpPrefix, pushUrl, pushing]);

    const handleCommit = React.useCallback(
        async (shouldPush = false) => {
            if (committing) return;
            if (!canCommit) {
                setCommitError('Your account does not have permission to commit changes.');
                return;
            }
            if (selectedPaths.length === 0) {
                setCommitError('Select at least one changed file to commit.');
                return;
            }
            if (commitSummary.trim().length === 0) {
                setCommitError('Enter a commit message before committing.');
                return;
            }

            setCommitting(true);
            setCommitError(null);

            const payload: Record<string, unknown> = {
                paths: selectedPaths,
                message: commitSummary.trim(),
                description: commitDescription.trim() || null,
            };
            if (shouldPush) {
                payload.push = true;
            }

            try {
                const resp = await cpFetch(
                    commitUrl,
                    {
                        method: 'POST',
                        credentials: 'same-origin',
                        headers: buildJsonHeaders(),
                        body: JSON.stringify(payload),
                    },
                    { cpPrefix },
                );
                if (!mountedRef.current) return;

                const body = (await resp.json().catch(() => ({}))) as {
                    ok?: boolean;
                    pushed?: boolean;
                    message?: string;
                    errors?: Record<string, string>;
                };
                if (!mountedRef.current) return;

                if (!resp.ok || !body.ok) {
                    const errMsg =
                        body.message ||
                        Object.values(body.errors ?? {})[0] ||
                        `Commit failed (HTTP ${resp.status}).`;
                    setCommitError(errMsg);
                    toast.error(errMsg);
                    return;
                }

                if (shouldPush && body.pushed === false) {
                    toast.warning(body.message || 'Committed locally, but push failed.');
                } else {
                    toast.success(body.message || 'Committed changes cleanly.');
                }
                setCommitSummary('');
                setCommitDescription('');
                setCommitError(null);
                router.reload();
            } catch {
                if (mountedRef.current) {
                    const msg = 'Network error while committing changes.';
                    setCommitError(msg);
                    toast.error(msg);
                }
            } finally {
                if (mountedRef.current) {
                    setCommitting(false);
                }
            }
        },
        [canCommit, commitDescription, commitSummary, commitUrl, committing, cpPrefix, selectedPaths],
    );

    const handleConflictPushBranch = React.useCallback(async () => {
        if (!activeConflict || recoveringPr) return;
        setRecoveringPr(true);
        try {
            const resp = await cpFetch(
                activeConflict.pushBranchUrl,
                {
                    method: 'POST',
                    credentials: 'same-origin',
                    headers: buildJsonHeaders(),
                    body: JSON.stringify({ runId: activeConflict.runId }),
                },
                { cpPrefix },
            );
            if (!mountedRef.current) return;
            const body = (await resp.json().catch(() => ({}))) as {
                ok?: boolean;
                message?: string;
            };
            if (!mountedRef.current) return;
            if (!resp.ok || !body.ok) {
                toast.error(body.message || `Recovery branch push failed (HTTP ${resp.status}).`);
                return;
            }
            toast.success(body.message || 'Pushed recovery branch and opened Pull Request.');
            router.reload();
        } catch {
            if (mountedRef.current) {
                toast.error('Network error while pushing recovery branch.');
            }
        } finally {
            if (mountedRef.current) {
                setRecoveringPr(false);
            }
        }
    }, [activeConflict, cpPrefix, recoveringPr]);

    const handleRetryRun = React.useCallback(
        async (runId: string, retryUrl: string) => {
            if (retryingRunId) return;
            setRetryingRunId(runId);
            try {
                const resp = await cpFetch(
                    retryUrl,
                    {
                        method: 'POST',
                        credentials: 'same-origin',
                        headers: buildJsonHeaders(),
                        body: JSON.stringify({}),
                    },
                    { cpPrefix },
                );
                if (!mountedRef.current) return;
                const body = (await resp.json().catch(() => ({}))) as {
                    ok?: boolean;
                    message?: string;
                };
                if (!mountedRef.current) return;
                if (!resp.ok || !body.ok) {
                    toast.error(body.message || `Retry failed (HTTP ${resp.status}).`);
                    router.reload();
                    return;
                }
                toast.success(body.message || 'Retry dispatched.');
                router.reload();
            } catch {
                if (mountedRef.current) {
                    toast.error('Network error while retrying sync run.');
                }
            } finally {
                if (mountedRef.current) {
                    setRetryingRunId(null);
                }
            }
        },
        [cpPrefix, retryingRunId],
    );

    const handleCommitKeyDown = (event: React.KeyboardEvent<HTMLTextAreaElement>) => {
        if ((event.metaKey || event.ctrlKey) && event.key === 'Enter') {
            event.preventDefault();
            if (canSubmitCommit) {
                void handleCommit(pushAfterCommit && canPush && hasRemote && authReady);
            }
        }
    };

    const isActiveBinary = Boolean(activeDiff?.isBinary ?? activeFile?.isBinary);

    const renderDiffBody = (diff: FileDiffDto) => {
        if (diff.isBinary) {
            const binaryHeading =
                diff.status === 'added'
                    ? 'Binary file added'
                    : diff.status === 'deleted'
                      ? 'Binary file deleted'
                      : diff.status === 'renamed'
                        ? 'Binary file renamed'
                        : 'Binary file modified';
            return (
                <div
                    className="flex flex-col items-center justify-center gap-2 px-6 py-12 text-center"
                    data-testid="git-diff-binary"
                >
                    <FileCode2 className="h-6 w-6 text-ink-muted" strokeWidth={1.5} />
                    <p className="text-[13px] font-medium text-ink">{binaryHeading}</p>
                    <p className="max-w-sm text-[12px] text-ink-muted">
                        Text diff preview is disabled for binary files. The file can still be staged
                        and committed normally.
                    </p>
                </div>
            );
        }

        if (diff.hunks.length === 0) {
            return (
                <div className="px-6 py-12 text-center text-[12.5px] text-ink-muted">
                    No textual differences detected for this file.
                </div>
            );
        }

        return (
            <div className="overflow-x-auto">
                {diff.truncated && (
                    <div className="border-b border-warning-border bg-warning-soft px-4 py-2 text-[12px] text-draft">
                        Diff truncated at 1 MiB to keep the browser responsive.
                    </div>
                )}

                {diffMode === 'unified' ? (
                    <table
                        className="w-full border-collapse font-mono text-[12px] leading-[1.65]"
                        data-testid="git-diff-unified"
                    >
                        <tbody>
                            {diff.hunks.map((hunk, hIdx) => (
                                <React.Fragment key={`${hunk.header}-${hIdx}`}>
                                    <tr className="border-y border-border-row bg-subtle/60 text-ink-muted">
                                        <td className="w-10 select-none px-2 py-1 text-right text-[11px]" />
                                        <td className="w-10 select-none px-2 py-1 text-right text-[11px]" />
                                        <td className="px-3 py-1 text-[11.5px]">{hunk.header}</td>
                                    </tr>
                                    {hunk.lines.map((line, lIdx) => {
                                        const isAdded = line.kind === 'added';
                                        const isRemoved = line.kind === 'removed';
                                        return (
                                            <tr
                                                key={`${hIdx}-${lIdx}`}
                                                className={cn(
                                                    isAdded && 'bg-published-soft/80 text-published',
                                                    isRemoved && 'bg-danger-soft/80 text-danger',
                                                    !isAdded && !isRemoved && 'text-ink-secondary',
                                                )}
                                            >
                                                <td className="w-10 select-none px-2 py-0.5 text-right text-[11px] text-ink-disabled tabular-nums">
                                                    {line.oldLine ?? ''}
                                                </td>
                                                <td className="w-10 select-none border-r border-border-row px-2 py-0.5 text-right text-[11px] text-ink-disabled tabular-nums">
                                                    {line.newLine ?? ''}
                                                </td>
                                                <td className="whitespace-pre px-3 py-0.5">
                                                    <span className="mr-2 inline-block w-3 select-none opacity-80">
                                                        {isAdded ? '+' : isRemoved ? '-' : ' '}
                                                    </span>
                                                    {line.content}
                                                </td>
                                            </tr>
                                        );
                                    })}
                                </React.Fragment>
                            ))}
                        </tbody>
                    </table>
                ) : (
                    <table
                        className="w-full table-fixed border-collapse font-mono text-[12px] leading-[1.65]"
                        data-testid="git-diff-split"
                    >
                        <tbody>
                            {diff.hunks.map((hunk, hIdx) => {
                                const splitRows = buildSplitRows(hunk.lines);
                                return (
                                    <React.Fragment key={`${hunk.header}-${hIdx}`}>
                                        <tr className="border-y border-border-row bg-subtle/60 text-ink-muted">
                                            <td
                                                colSpan={4}
                                                className="px-3 py-1 text-[11.5px]"
                                            >
                                                {hunk.header}
                                            </td>
                                        </tr>
                                        {splitRows.map((row, rIdx) => {
                                            const leftRemoved = row.left?.kind === 'removed';
                                            const rightAdded = row.right?.kind === 'added';
                                            return (
                                                <tr key={`${hIdx}-s-${rIdx}`}>
                                                    <td
                                                        className={cn(
                                                            'w-10 select-none px-2 py-0.5 text-right text-[11px] text-ink-disabled tabular-nums',
                                                            leftRemoved && 'bg-danger-soft/80',
                                                        )}
                                                    >
                                                        {row.left?.oldLine ?? ''}
                                                    </td>
                                                    <td
                                                        className={cn(
                                                            'w-1/2 overflow-hidden whitespace-pre-wrap break-words border-r border-border-row px-2.5 py-0.5',
                                                            leftRemoved
                                                                ? 'bg-danger-soft/80 text-danger'
                                                                : 'text-ink-secondary',
                                                        )}
                                                    >
                                                        {row.left ? row.left.content : ''}
                                                    </td>
                                                    <td
                                                        className={cn(
                                                            'w-10 select-none px-2 py-0.5 text-right text-[11px] text-ink-disabled tabular-nums',
                                                            rightAdded && 'bg-published-soft/80',
                                                        )}
                                                    >
                                                        {row.right?.newLine ?? ''}
                                                    </td>
                                                    <td
                                                        className={cn(
                                                            'w-1/2 overflow-hidden whitespace-pre-wrap break-words px-2.5 py-0.5',
                                                            rightAdded
                                                                ? 'bg-published-soft/80 text-published'
                                                                : 'text-ink-secondary',
                                                        )}
                                                    >
                                                        {row.right ? row.right.content : ''}
                                                    </td>
                                                </tr>
                                            );
                                        })}
                                    </React.Fragment>
                                );
                            })}
                        </tbody>
                    </table>
                )}
            </div>
        );
    };

    const renderCommitsTable = (rows: readonly GitCommitRowDto[]) => {
        if (rows.length === 0) {
            return (
                <div className="px-5 py-6 text-[13px] text-ink-muted">
                    No commits recorded on <code className="font-mono">{summary.branch}</code> yet.
                </div>
            );
        }

        return (
            <ul className="divide-y divide-border-row" data-testid="git-commits-list">
                {rows.map((commit) => (
                    <li
                        key={commit.hash}
                        className="flex flex-wrap items-center justify-between gap-3 px-5 py-3 text-[13px] transition-colors hover:bg-subtle/40"
                    >
                        <div className="flex min-w-0 flex-1 items-center gap-3">
                            <code className="shrink-0 font-mono text-[12px] text-ink-secondary tabular-nums">
                                {commit.shortHash}
                            </code>
                            <span className="truncate font-medium text-ink">{commit.summary}</span>
                            {commit.isUnpushed && (
                                <span className="shrink-0 rounded-sm border border-border bg-subtle px-1.5 py-0.5 text-[11px] text-ink-muted">
                                    not pushed
                                </span>
                            )}
                        </div>
                        <div className="flex shrink-0 items-center gap-4">
                            <div className="flex items-center gap-2">
                                {commit.isMcp ? (
                                    <span className="grid h-5 w-5 place-items-center rounded-full bg-ai-soft text-ai">
                                        <AiIcon className="h-3 w-3" strokeWidth={2} />
                                    </span>
                                ) : (
                                    <span className="grid h-5 w-5 place-items-center rounded-full bg-subtle text-[10px] font-semibold text-ink-secondary">
                                        {commit.authorInitials}
                                    </span>
                                )}
                                <span
                                    className={cn(
                                        'text-[12.5px]',
                                        commit.isMcp ? 'font-medium text-ai' : 'text-ink-secondary',
                                    )}
                                >
                                    {commit.authorName}
                                </span>
                            </div>
                            <span
                                className="w-20 text-right text-[12px] text-ink-muted tabular-nums"
                                title={commit.committedAt}
                            >
                                {commit.committedRelative}
                            </span>
                        </div>
                    </li>
                ))}
            </ul>
        );
    };

    const renderSyncRunsTable = (rows: readonly GitSyncRunRowDto[]) => {
        if (rows.length === 0) {
            return (
                <div className="px-5 py-6 text-[13px] text-ink-muted" data-testid="git-sync-runs-empty">
                    No remote sync runs recorded yet.
                </div>
            );
        }

        return (
            <ul className="divide-y divide-border-row" data-testid="git-sync-runs-list">
                {rows.map((run) => {
                    const branchRef =
                        run.targetBranch && run.targetBranch !== run.branch
                            ? `${run.branch} → ${run.targetBranch}`
                            : run.branch;
                    const isErrorRow = run.status === 'failed' || run.status === 'conflict';
                    const timeLabel = run.completedRelative || run.dispatchedRelative;
                    const isRetrying = retryingRunId === run.runId;

                    return (
                        <li
                            key={run.runId}
                            data-testid={`git-sync-run-${run.runId}`}
                            className="grid grid-cols-1 items-center gap-2 px-5 py-2.5 text-[13px] text-ink-secondary transition-colors hover:bg-subtle/40 md:grid-cols-[136px_132px_minmax(120px,180px)_minmax(0,1fr)_136px] md:gap-3"
                        >
                            <div className="flex items-center">
                                <SyncStatusChip run={run} />
                            </div>

                            <div className="truncate font-medium text-ink">
                                {formatSyncTrigger(run.trigger, run.mode)}
                            </div>

                            <div className="truncate font-mono text-[12px] text-ink-secondary">
                                {branchRef}
                            </div>

                            <div className="flex min-w-0 items-center gap-2 truncate text-[12.5px] text-ink-secondary">
                                {isErrorRow ? (
                                    <span
                                        className="truncate text-ink-secondary"
                                        title={run.errorMessage || undefined}
                                    >
                                        {run.conflictedFiles.length > 0
                                            ? `Rebase aborted cleanly (${run.conflictedFiles.length} ${run.conflictedFiles.length === 1 ? 'file' : 'files'})`
                                            : run.errorMessage ||
                                              (run.status === 'conflict'
                                                  ? 'Push blocked by remote conflict'
                                                  : 'Sync failed')}
                                    </span>
                                ) : run.shortHash ? (
                                    <span className="inline-flex min-w-0 items-center gap-1.5 truncate">
                                        <code className="font-mono text-[12px] font-medium text-ink tabular-nums">
                                            {run.shortHash}
                                        </code>
                                        {run.commitsPushed > 0 && (
                                            <span className="text-ink-muted tabular-nums">
                                                · {run.commitsPushed}{' '}
                                                {run.commitsPushed === 1 ? 'commit' : 'commits'}
                                            </span>
                                        )}
                                    </span>
                                ) : run.triggeredByName ? (
                                    <span className="truncate text-ink-muted">
                                        by {run.triggeredByName}
                                    </span>
                                ) : null}
                            </div>

                            <div className="flex items-center justify-between gap-2 font-mono text-[12px] text-ink-muted tabular-nums md:justify-end">
                                <span title={run.completedAt || run.dispatchedAt}>{timeLabel}</span>
                                {run.canRetry && canPush && (
                                    <button
                                        type="button"
                                        disabled={Boolean(retryingRunId)}
                                        data-testid={`git-sync-retry-${run.runId}`}
                                        onClick={() => void handleRetryRun(run.runId, run.retryUrl)}
                                        className="font-sans text-[12.5px] font-medium text-ink underline decoration-signal-strong underline-offset-2 transition-opacity hover:opacity-80 disabled:cursor-not-allowed disabled:opacity-50 cursor-pointer"
                                    >
                                        {isRetrying ? 'Retrying…' : 'Retry'}
                                    </button>
                                )}
                            </div>
                        </li>
                    );
                })}
            </ul>
        );
    };

    const commitCountLabel =
        selectedPaths.length === 1
            ? 'Commit 1 change'
            : `Commit ${selectedPaths.length} changes`;
    const commitAndPushCountLabel =
        selectedPaths.length === 1
            ? 'Commit & push 1 change'
            : `Commit & push ${selectedPaths.length} changes`;
    const pushCountLabel = isGithubApi
        ? 'Sync now'
        : summary.ahead > 0
          ? `Push ${summary.ahead} ${summary.ahead === 1 ? 'commit' : 'commits'}`
          : isPullRequestMode
            ? 'Push PR'
            : 'Push';

    const autoSyncPillLabel = React.useMemo(() => {
        if (pushConfig?.autoPush && pushConfig.queueEnabled) {
            return `Auto-sync · ${pushConfig.dispatchDelaySeconds}s queue`;
        }
        if (pushConfig?.autoPush) {
            return 'Auto-push enabled';
        }
        if (summary.autoCommit && pushConfig?.queueEnabled) {
            return `Auto-commit · ${pushConfig.dispatchDelaySeconds}s queue`;
        }
        if (summary.autoCommit) {
            return 'Auto-commit enabled';
        }
        return null;
    }, [pushConfig, summary.autoCommit]);

    const showSyncActivityCard =
        isGitActive &&
        (syncRuns !== undefined ||
            Boolean(workerHealth?.workerLikelyIdle) ||
            pendingMutationsCount > 0 ||
            hasRemote);

    const conflictPrefix = pushConfig?.prBranchPrefix || 'stoke/';

    return (
        <>
            <Head title="Git" />

            <StudioLayout activeSection="git" breadcrumbs={[{ label: 'Git' }]}>
                <div className="mx-auto max-w-[1280px] space-y-5">
                    {/* Header (`frame:up1fxjped7`, `frame:90bfqweucb`, `frame:sd4lldpdzn`) */}
                    <header className="flex flex-wrap items-end justify-between gap-4">
                        <div className="space-y-1.5">
                            <div className="text-[11px] font-medium uppercase tracking-[0.08em] text-ink-muted">
                                Version Control
                            </div>
                            <h1 className="text-[24px] font-semibold tracking-[-0.02em] text-ink leading-tight">
                                Git
                            </h1>
                            {(isGitActive ||
                                Boolean(autoSyncPillLabel) ||
                                pendingMutationsCount > 0) && (
                                <div className="flex flex-wrap items-center gap-x-2.5 gap-y-1.5 pt-0.5 text-[12.5px] text-ink-secondary">
                                    {isGitActive && (
                                        <span className="inline-flex items-center gap-1.5 rounded-sm border border-border bg-surface px-2 py-0.5 font-mono text-[12px] font-medium text-ink">
                                            <GitBranch
                                                className="h-3.5 w-3.5 text-signal-strong"
                                                strokeWidth={1.75}
                                                aria-hidden="true"
                                            />
                                            <span>{summary.branch}</span>
                                        </span>
                                    )}

                                    {isGithubApi && (
                                        <span
                                            data-testid="git-transport-badge"
                                            className="inline-flex items-center gap-1.5 rounded-sm border border-border bg-subtle px-2 py-0.5 font-mono text-[12px] text-ink-secondary"
                                        >
                                            <GitHubIcon
                                                className="h-3.5 w-3.5 shrink-0 text-ink-muted"
                                                strokeWidth={1.75}
                                                aria-hidden="true"
                                            />
                                            <span>
                                                GitHub API
                                                {apiRepository ? ` · ${apiRepository}` : ''}
                                            </span>
                                        </span>
                                    )}

                                    {summary.isRepo && !isGithubApi && remote && (
                                        <span
                                            data-testid="git-remote-badge"
                                            className="inline-flex items-center gap-1.5 rounded-sm border border-border bg-subtle px-2 py-0.5 font-mono text-[12px] text-ink-secondary"
                                        >
                                            {remote.githubRepo || remote.isGithubCom ? (
                                                <GitHubIcon
                                                    className="h-3.5 w-3.5 shrink-0 text-ink-muted"
                                                    strokeWidth={1.75}
                                                    aria-hidden="true"
                                                />
                                            ) : (
                                                <Globe2
                                                    className="h-3.5 w-3.5 shrink-0 text-ink-muted"
                                                    strokeWidth={1.75}
                                                    aria-hidden="true"
                                                />
                                            )}
                                            <span>{formatRemoteLabel(remote)}</span>
                                        </span>
                                    )}

                                    {summary.isRepo && remote?.hasEmbeddedCredentials && (
                                        <span
                                            data-testid="git-embedded-creds-warning"
                                            className="inline-flex items-center gap-1 rounded-sm border border-danger-border bg-danger-soft px-2 py-0.5 text-[11.5px] font-medium text-danger"
                                        >
                                            <AlertTriangle
                                                className="h-3 w-3 shrink-0"
                                                aria-hidden="true"
                                            />
                                            <span>Remove credentials from remote URL</span>
                                        </span>
                                    )}

                                    {summary.isRepo && summary.ahead > 0 && (
                                        <span className="inline-flex items-center gap-1 tabular-nums text-ink-secondary">
                                            <ArrowUp
                                                className="h-3.5 w-3.5 text-ink-muted"
                                                aria-hidden="true"
                                            />
                                            <span>
                                                {summary.ahead} ahead of {remoteName}
                                                {summary.behind > 0
                                                    ? ` · ${summary.behind} behind`
                                                    : ''}
                                            </span>
                                        </span>
                                    )}

                                    {summary.isRepo && summary.ahead === 0 && summary.behind > 0 && (
                                        <span className="inline-flex items-center gap-1 tabular-nums text-ink-secondary">
                                            <ArrowDown
                                                className="h-3.5 w-3.5 text-ink-muted"
                                                aria-hidden="true"
                                            />
                                            <span>
                                                {summary.behind} behind {remoteName}
                                            </span>
                                        </span>
                                    )}

                                    {isGitActive &&
                                        (summary.lastCommitRelative ||
                                            commits?.[0]?.committedRelative) && (
                                            <span className="text-ink-muted">
                                                · Last committed{' '}
                                                {summary.lastCommitRelative ||
                                                    commits?.[0]?.committedRelative}
                                                {summary.lastCommitAuthor ||
                                                commits?.[0]?.authorName
                                                    ? ` by ${
                                                          summary.lastCommitAuthor ||
                                                          commits?.[0]?.authorName
                                                      }`
                                                    : ''}
                                            </span>
                                        )}

                                    {autoSyncPillLabel && (
                                        <span
                                            data-testid="git-autosync-pill"
                                            className="inline-flex items-center gap-1.5 rounded-sm border border-border bg-subtle px-2 py-0.5 text-[11.5px] font-medium text-ink-secondary"
                                        >
                                            <Timer
                                                className="h-3 w-3 text-ink-muted"
                                                strokeWidth={1.75}
                                                aria-hidden="true"
                                            />
                                            <span>{autoSyncPillLabel}</span>
                                        </span>
                                    )}

                                    {pendingMutationsCount > 0 && (
                                        <span
                                            data-testid="git-pending-mutations-pill"
                                            className="inline-flex items-center gap-1 rounded-sm border border-scheduled/25 bg-scheduled-soft px-2 py-0.5 font-mono text-[11.5px] font-medium text-scheduled tabular-nums"
                                        >
                                            <Clock
                                                className="h-3 w-3"
                                                strokeWidth={1.75}
                                                aria-hidden="true"
                                            />
                                            <span>
                                                {pendingMutationsCount}{' '}
                                                {pendingMutationsCount === 1 ? 'edit' : 'edits'}{' '}
                                                queued
                                            </span>
                                        </span>
                                    )}
                                </div>
                            )}
                        </div>

                        <div className="flex flex-wrap items-center gap-2">
                            {!hasRemote && canManageGit && gitSettingsUrl && (
                                <Button
                                    asChild
                                    variant="outline"
                                    size="sm"
                                    className="h-9 gap-1.5 px-3 text-[13px]"
                                >
                                    <Link href={gitSettingsUrl} data-testid="git-configure-remote-link">
                                        <Settings className="h-3.5 w-3.5" strokeWidth={1.75} />
                                        <span>Git settings</span>
                                    </Link>
                                </Button>
                            )}

                            {canShowRemoteActions && !isGithubApi && fetchUrl ? (
                                <Button
                                    type="button"
                                    variant="outline"
                                    size="sm"
                                    disabled={fetching || pushing}
                                    onClick={() => void handleFetch()}
                                    data-testid="git-fetch-btn"
                                    className="h-9 gap-1.5 px-3 text-[13px]"
                                >
                                    <RefreshCw
                                        className={cn('h-3.5 w-3.5', fetching && 'animate-spin')}
                                        strokeWidth={1.75}
                                    />
                                    <span>{fetching ? 'Fetching…' : 'Fetch'}</span>
                                </Button>
                            ) : (
                                <Button
                                    type="button"
                                    variant="outline"
                                    size="sm"
                                    disabled={refreshing}
                                    onClick={handleRefresh}
                                    className="h-9 gap-1.5 px-3 text-[13px]"
                                >
                                    <RefreshCw
                                        className={cn('h-3.5 w-3.5', refreshing && 'animate-spin')}
                                        strokeWidth={1.75}
                                    />
                                    <span>Refresh</span>
                                </Button>
                            )}

                            {canShowRemoteActions && (
                                <Tooltip>
                                    <TooltipTrigger asChild>
                                        <span className="inline-flex">
                                            <Button
                                                type="button"
                                                variant="outline"
                                                size="sm"
                                                disabled={!canPushNow}
                                                onClick={() => void handlePush()}
                                                data-testid="git-push-btn"
                                                className="h-9 gap-1.5 px-3 text-[13px] tabular-nums"
                                            >
                                                {pushing ? (
                                                    <Loader2 className="h-3.5 w-3.5 animate-spin" />
                                                ) : (
                                                    <ArrowUpFromLine
                                                        className="h-3.5 w-3.5"
                                                        strokeWidth={1.75}
                                                    />
                                                )}
                                                <span>{pushing ? 'Pushing…' : pushCountLabel}</span>
                                            </Button>
                                        </span>
                                    </TooltipTrigger>
                                    {!authReady && (
                                        <TooltipContent>
                                            Configure Git credentials in .env (Settings → Git) to push.
                                        </TooltipContent>
                                    )}
                                </Tooltip>
                            )}

                            {summary.isRepo && changes.length > 0 && (
                                canCommit && canShowRemoteActions ? (
                                    <div className="inline-flex items-stretch">
                                        <Button
                                            type="button"
                                            size="sm"
                                            disabled={
                                                !canSubmitCommit ||
                                                (pushAfterCommit && !authReady)
                                            }
                                            onClick={() =>
                                                void handleCommit(
                                                    pushAfterCommit && authReady,
                                                )
                                            }
                                            data-testid="git-commit-submit"
                                            className="h-9 gap-2 rounded-r-none px-3.5 text-[13px]"
                                        >
                                            {committing ? (
                                                <Loader2 className="h-3.5 w-3.5 animate-spin" />
                                            ) : (
                                                <GitCommitHorizontal
                                                    className="h-4 w-4"
                                                    strokeWidth={1.75}
                                                />
                                            )}
                                            <span>
                                                {committing
                                                    ? 'Committing…'
                                                    : pushAfterCommit
                                                      ? commitAndPushCountLabel
                                                      : commitCountLabel}
                                            </span>
                                        </Button>
                                        <DropdownMenu>
                                            <DropdownMenuTrigger asChild>
                                                <Button
                                                    type="button"
                                                    size="sm"
                                                    disabled={!canSubmitCommit}
                                                    aria-label="More commit options"
                                                    data-testid="git-commit-split-trigger"
                                                    className="h-9 rounded-l-none border-l border-on-accent/20 px-2"
                                                >
                                                    <ChevronDown
                                                        className="h-3.5 w-3.5"
                                                        strokeWidth={1.75}
                                                    />
                                                </Button>
                                            </DropdownMenuTrigger>
                                            <DropdownMenuContent align="end" className="w-48">
                                                <DropdownMenuItem
                                                    disabled={!canSubmitCommit}
                                                    onSelect={() => void handleCommit(false)}
                                                >
                                                    <GitCommitHorizontal className="mr-2 h-3.5 w-3.5" />
                                                    <span>Commit only</span>
                                                </DropdownMenuItem>
                                                <DropdownMenuItem
                                                    disabled={!canSubmitCommit || !authReady}
                                                    data-testid="git-menu-commit-and-push"
                                                    onSelect={() => void handleCommit(true)}
                                                >
                                                    <ArrowUpFromLine className="mr-2 h-3.5 w-3.5" />
                                                    <span>Commit &amp; push</span>
                                                </DropdownMenuItem>
                                            </DropdownMenuContent>
                                        </DropdownMenu>
                                    </div>
                                ) : (
                                    <Button
                                        type="button"
                                        size="sm"
                                        disabled={!canSubmitCommit}
                                        onClick={() => void handleCommit(false)}
                                        data-testid="git-commit-submit"
                                        className="h-9 gap-2 px-3.5 text-[13px]"
                                    >
                                        {committing ? (
                                            <Loader2 className="h-3.5 w-3.5 animate-spin" />
                                        ) : (
                                            <GitCommitHorizontal
                                                className="h-4 w-4"
                                                strokeWidth={1.75}
                                            />
                                        )}
                                        <span>{committing ? 'Committing…' : commitCountLabel}</span>
                                    </Button>
                                )
                            )}
                        </div>
                    </header>

                    {/* Conflict & Protected-Branch Recovery Banner (`frame:sd4lldpdzn`) */}
                    {isGitActive && activeConflict && (
                        <section
                            role="alert"
                            data-testid="git-recovery-banner"
                            className="flex flex-col gap-4 rounded-lg border border-danger-border bg-danger-soft px-4 py-3.5 lg:flex-row lg:items-start lg:justify-between"
                        >
                            <div className="flex min-w-0 flex-1 items-start gap-3">
                                <AlertTriangle
                                    className="mt-0.5 h-4 w-4 shrink-0 text-danger"
                                    strokeWidth={1.75}
                                    aria-hidden="true"
                                />
                                <div className="min-w-0 space-y-2">
                                    <h2 className="text-[14px] font-semibold leading-snug text-danger">
                                        {activeConflict.kind === 'protected_branch'
                                            ? `Push to ${activeConflict.branch} blocked — branch is protected`
                                            : `Push to ${activeConflict.branch} blocked — remote diverged`}
                                    </h2>
                                    <p className="text-[13px] leading-relaxed text-ink">
                                        {activeConflict.message}
                                    </p>

                                    {activeConflict.conflictedFiles.length > 0 && (
                                        <div
                                            className="flex flex-wrap gap-1.5 pt-0.5"
                                            data-testid="git-conflict-files"
                                        >
                                            {activeConflict.conflictedFiles.map((filePath) => (
                                                <code
                                                    key={filePath}
                                                    className="rounded-sm border border-border bg-surface px-2 py-0.5 font-mono text-[12px] text-ink"
                                                >
                                                    {filePath}
                                                </code>
                                            ))}
                                        </div>
                                    )}

                                    {canManageGit &&
                                        activeConflict.kind === 'protected_branch' &&
                                        gitSettingsUrl && (
                                            <p className="text-[12px] text-ink-secondary">
                                                Prefer automatic Pull Requests?{' '}
                                                <Link
                                                    href={gitSettingsUrl}
                                                    className="font-medium text-ink underline decoration-signal-strong underline-offset-2"
                                                >
                                                    Switch to Pull Request mode in Settings
                                                </Link>
                                            </p>
                                        )}
                                </div>
                            </div>

                            {canPush && (
                                <div className="flex shrink-0 flex-col items-start gap-1.5 lg:items-end">
                                    <div className="flex flex-wrap items-center gap-2">
                                        <Button
                                            type="button"
                                            variant="outline"
                                            size="sm"
                                            disabled={
                                                Boolean(retryingRunId) || recoveringPr || !authReady
                                            }
                                            data-testid="git-conflict-retry-btn"
                                            onClick={() =>
                                                void handleRetryRun(
                                                    activeConflict.runId,
                                                    activeConflict.retryUrl,
                                                )
                                            }
                                            className="h-9 border-border-strong bg-surface px-3 text-[13px] text-ink hover:bg-subtle"
                                        >
                                            {retryingRunId === activeConflict.runId ? (
                                                <>
                                                    <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />
                                                    <span>Retrying…</span>
                                                </>
                                            ) : (
                                                'Retry push'
                                            )}
                                        </Button>

                                        <Button
                                            type="button"
                                            size="sm"
                                            disabled={
                                                recoveringPr || Boolean(retryingRunId) || !authReady
                                            }
                                            data-testid="git-conflict-open-pr-btn"
                                            onClick={() => void handleConflictPushBranch()}
                                            className="h-9 gap-1.5 px-3.5 text-[13px]"
                                        >
                                            {recoveringPr ? (
                                                <Loader2 className="h-3.5 w-3.5 animate-spin" />
                                            ) : (
                                                <GitPullRequest
                                                    className="h-3.5 w-3.5"
                                                    strokeWidth={1.75}
                                                />
                                            )}
                                            <span>
                                                {recoveringPr
                                                    ? 'Creating branch…'
                                                    : activeConflict.canOpenPr
                                                      ? 'Push to branch & open PR'
                                                      : 'Push to recovery branch'}
                                            </span>
                                        </Button>
                                    </div>
                                    <span className="font-mono text-[11px] text-ink-muted">
                                        Creates {conflictPrefix}conflict-… → {activeConflict.branch}
                                    </span>
                                </div>
                            )}
                        </section>
                    )}

                    {/* Non-Git Workspace Empty State */}
                    {!isGitActive && (
                        <section
                            className="rounded-xl border border-border bg-surface px-6 py-12 text-center"
                            data-testid="git-not-repo-state"
                        >
                            <div className="mx-auto flex max-w-md flex-col items-center gap-2.5">
                                <span className="grid h-10 w-10 place-items-center rounded-full bg-subtle text-ink-muted">
                                    <GitBranch className="h-5 w-5" strokeWidth={1.75} />
                                </span>
                                <h2 className="text-[15px] font-semibold text-ink">
                                    Not a Git repository
                                </h2>
                                <p className="text-[13px] leading-relaxed text-ink-secondary">
                                    This workspace stores content in Git-ready flat files, but no{' '}
                                    <code className="font-mono text-[12px]">.git</code> repository
                                    is initialized at the workspace root. Run{' '}
                                    <code className="rounded-xs bg-subtle px-1.5 py-0.5 font-mono text-[12px] text-ink">
                                        git init -b main
                                    </code>{' '}
                                    or configure GitHub API transport in Settings to sync edits.
                                </p>
                                {canManageGit && gitSettingsUrl && (
                                    <Button
                                        asChild
                                        variant="outline"
                                        size="sm"
                                        className="mt-2 h-9 gap-1.5 px-3 text-[13px]"
                                    >
                                        <Link href={gitSettingsUrl}>
                                            <Settings className="h-3.5 w-3.5" strokeWidth={1.75} />
                                            <span>Configure GitHub API in Settings</span>
                                        </Link>
                                    </Button>
                                )}
                            </div>
                        </section>
                    )}

                    {/* GitHub API Stateless Pending Queue / Synced State */}
                    {isGithubApi && changes.length === 0 && (
                        <section
                            className="rounded-xl border border-border bg-surface px-6 py-10 text-center"
                            data-testid="git-api-synced-state"
                        >
                            <div className="mx-auto flex max-w-md flex-col items-center gap-2.5">
                                <span className="grid h-10 w-10 place-items-center rounded-full bg-published-soft text-published">
                                    <CheckCircle2 className="h-5 w-5" strokeWidth={1.75} />
                                </span>
                                <h2 className="text-[15px] font-semibold text-ink">
                                    Synced via GitHub API
                                </h2>
                                <p className="text-[13px] text-ink-secondary">
                                    No pending content edits are waiting to commit to{' '}
                                    <code className="font-mono text-[12px] text-ink">
                                        {apiRepository || 'GitHub'}
                                    </code>{' '}
                                    (<code className="font-mono text-[12px] text-ink">{summary.branch}</code>).
                                </p>
                            </div>
                        </section>
                    )}

                    {isGithubApi && changes.length > 0 && (
                        <section
                            data-testid="git-api-pending-card"
                            className="overflow-hidden rounded-xl border border-border bg-surface"
                        >
                            <div className="flex flex-wrap items-center justify-between gap-3 border-b border-border px-5 py-3">
                                <div className="flex items-baseline gap-2">
                                    <h2 className="text-[13.5px] font-semibold text-ink">
                                        Pending sync queue
                                    </h2>
                                    <span className="text-[12px] text-ink-muted tabular-nums">
                                        {changes.length} {changes.length === 1 ? 'file' : 'files'}
                                    </span>
                                </div>
                                {canShowRemoteActions && (
                                    <Button
                                        type="button"
                                        size="sm"
                                        disabled={!canPushNow}
                                        data-testid="git-api-sync-now-btn"
                                        onClick={() => void handlePush()}
                                        className="h-8 gap-1.5 px-3 text-[12.5px]"
                                    >
                                        {pushing ? (
                                            <Loader2 className="h-3.5 w-3.5 animate-spin" />
                                        ) : (
                                            <ArrowUpFromLine
                                                className="h-3.5 w-3.5"
                                                strokeWidth={1.75}
                                            />
                                        )}
                                        <span>{pushing ? 'Syncing…' : 'Sync now'}</span>
                                    </Button>
                                )}
                            </div>

                            <ul className="divide-y divide-border-row">
                                {changes.map((file) => (
                                    <li
                                        key={file.path}
                                        className="flex items-center justify-between gap-3 px-5 py-2.5 text-[12.5px]"
                                    >
                                        <div className="flex min-w-0 flex-1 items-center gap-2.5">
                                            <span
                                                className={cn(
                                                    'grid h-5 w-5 shrink-0 place-items-center rounded-[4px] border font-mono text-[11px] font-semibold',
                                                    statusBadgeTone(file.statusCode),
                                                )}
                                            >
                                                {file.statusCode}
                                            </span>
                                            <span className="min-w-0 truncate font-mono text-[12px] text-ink">
                                                {file.path}
                                            </span>
                                        </div>
                                        <div className="flex shrink-0 items-center gap-2">
                                            {file.byMcp && (
                                                <span className="inline-flex items-center gap-1 rounded-xs border border-ai-border bg-ai-soft px-1.5 py-0.5 text-[10.5px] font-medium text-ai">
                                                    <AiIcon className="h-2.5 w-2.5" />
                                                    <span>MCP</span>
                                                </span>
                                            )}
                                            <span className="rounded-xs border border-border bg-subtle px-1.5 py-0.5 text-[11px] text-ink-muted">
                                                {file.status === 'deleted' ? 'Delete' : 'Upsert'}
                                            </span>
                                        </div>
                                    </li>
                                ))}
                            </ul>
                        </section>
                    )}

                    {/* Clean Working Tree Empty State */}
                    {summary.isRepo && !isGithubApi && changes.length === 0 && (
                        <section
                            className="rounded-xl border border-border bg-surface px-6 py-12 text-center"
                            data-testid="git-clean-state"
                        >
                            <div className="mx-auto flex max-w-md flex-col items-center gap-2.5">
                                <span className="grid h-10 w-10 place-items-center rounded-full bg-published-soft text-published">
                                    <CheckCircle2 className="h-5 w-5" strokeWidth={1.75} />
                                </span>
                                <h2 className="text-[15px] font-semibold text-ink">
                                    Nothing to commit
                                </h2>
                                <p className="text-[13px] text-ink-secondary">
                                    All tracked content, media, blueprints, templates, and config
                                    files on{' '}
                                    <code className="font-mono text-[12px] text-ink">
                                        {summary.branch}
                                    </code>{' '}
                                    match HEAD.
                                </p>
                            </div>
                        </section>
                    )}

                    {/* Split Workspace: Changed Files + Commit Composer | Diff Viewer */}
                    {summary.isRepo && !isGithubApi && changes.length > 0 && (
                        <div className="grid items-start gap-5 lg:grid-cols-[minmax(320px,388px)_minmax(0,1fr)]">
                            {/* Left Column: Changes list + Commit message */}
                            <div className="space-y-4">
                                <section className="overflow-hidden rounded-xl border border-border bg-surface">
                                    <div className="flex items-center justify-between border-b border-border px-4 py-3">
                                        <div className="flex items-baseline gap-2">
                                            <h2 className="text-[13.5px] font-semibold text-ink">
                                                Changes
                                            </h2>
                                            <span className="text-[12px] text-ink-muted tabular-nums">
                                                {changes.length}{' '}
                                                {changes.length === 1 ? 'file' : 'files'}
                                            </span>
                                        </div>
                                        <button
                                            type="button"
                                            onClick={toggleAllPaths}
                                            className="text-[12px] font-medium text-ink-secondary hover:text-ink cursor-pointer"
                                        >
                                            {allSelected ? 'Deselect all' : 'Select all'}
                                        </button>
                                    </div>

                                    <div className="divide-y divide-border-row">
                                        {groupedChanges.map((group) => (
                                            <div key={group.category} className="py-2">
                                                <div className="flex items-center gap-1.5 px-4 pb-1 pt-1 text-[10.5px] font-semibold uppercase tracking-[0.06em] text-ink-muted">
                                                    <span>{group.label}</span>
                                                    <span className="tabular-nums">
                                                        {group.items.length}
                                                    </span>
                                                </div>
                                                <ul>
                                                    {group.items.map((file) => {
                                                        const isSelected = selectedSet.has(
                                                            file.path,
                                                        );
                                                        const isActive = activePath === file.path;
                                                        return (
                                                            <li
                                                                key={file.path}
                                                                className={cn(
                                                                    'relative flex items-center gap-2.5 px-4 py-2 transition-colors',
                                                                    isActive
                                                                        ? 'bg-row-selected'
                                                                        : 'hover:bg-interactive-hover',
                                                                )}
                                                            >
                                                                {isActive && (
                                                                    <span
                                                                        className="pointer-events-none absolute inset-y-1 left-0 w-[3px] rounded-r-[3px] bg-signal"
                                                                        aria-hidden="true"
                                                                    />
                                                                )}
                                                                <Checkbox
                                                                    checked={isSelected}
                                                                    disabled={!canCommit}
                                                                    aria-label={`Select ${file.path}`}
                                                                    onCheckedChange={() =>
                                                                        togglePath(file.path)
                                                                    }
                                                                />
                                                                <button
                                                                    type="button"
                                                                    onClick={() =>
                                                                        setActivePath(file.path)
                                                                    }
                                                                    className="flex min-w-0 flex-1 items-center gap-2 text-left cursor-pointer"
                                                                >
                                                                    <span
                                                                        className={cn(
                                                                            'grid h-5 w-5 shrink-0 place-items-center rounded-[4px] border font-mono text-[11px] font-semibold',
                                                                            statusBadgeTone(
                                                                                file.statusCode,
                                                                            ),
                                                                        )}
                                                                    >
                                                                        {file.statusCode}
                                                                    </span>
                                                                    <span
                                                                        className="min-w-0 flex-1 truncate font-mono text-[12px]"
                                                                        title={file.path}
                                                                    >
                                                                        {file.dirPath && (
                                                                            <span className="text-ink-muted">
                                                                                {formatCompactDir(
                                                                                    file.dirPath,
                                                                                )}
                                                                            </span>
                                                                        )}
                                                                        <span className="font-semibold text-ink">
                                                                            {file.fileName}
                                                                        </span>
                                                                    </span>
                                                                    {file.byMcp && (
                                                                        <span
                                                                            className="inline-flex shrink-0 items-center gap-1 rounded-xs border border-ai-border bg-ai-soft px-1.5 py-0.5 text-[10.5px] font-medium text-ai"
                                                                            title={
                                                                                file.mcpActor
                                                                                    ? `Modified via MCP (${file.mcpActor})`
                                                                                    : 'Modified via MCP'
                                                                            }
                                                                        >
                                                                            <AiIcon className="h-2.5 w-2.5" />
                                                                            <span>MCP</span>
                                                                        </span>
                                                                    )}
                                                                </button>
                                                            </li>
                                                        );
                                                    })}
                                                </ul>
                                            </div>
                                        ))}
                                    </div>
                                </section>

                                {/* Commit Message Composer (`frame:up1fxjped7`, `frame:90bfqweucb`) */}
                                <section className="space-y-3 rounded-xl border border-border bg-surface p-4">
                                    <div className="flex items-center justify-between">
                                        <h2 className="text-[13.5px] font-semibold text-ink">
                                            Commit message
                                        </h2>
                                        {!canCommit && (
                                            <span className="text-[11.5px] text-ink-muted">
                                                Read-only access
                                            </span>
                                        )}
                                    </div>

                                    <div className="overflow-hidden rounded-lg border border-border bg-surface focus-within:border-border-focus focus-within:ring-2 focus-within:ring-ring-accent">
                                        <textarea
                                            rows={2}
                                            value={commitSummary}
                                            disabled={!canCommit || committing}
                                            onChange={(e) => {
                                                setCommitError(null);
                                                setCommitSummary(e.target.value);
                                            }}
                                            onKeyDown={handleCommitKeyDown}
                                            aria-label="Commit summary"
                                            placeholder="content: describe your flat-file changes"
                                            className="w-full resize-none bg-transparent px-3 py-2.5 text-[13px] font-medium text-ink placeholder:text-ink-disabled focus:outline-none disabled:cursor-not-allowed disabled:opacity-60"
                                        />
                                        <div className="border-t border-border-row">
                                            <textarea
                                                rows={2}
                                                value={commitDescription}
                                                disabled={!canCommit || committing}
                                                onChange={(e) =>
                                                    setCommitDescription(e.target.value)
                                                }
                                                onKeyDown={handleCommitKeyDown}
                                                aria-label="Commit description"
                                                placeholder="Optional description…"
                                                className="w-full resize-none bg-transparent px-3 py-2 text-[12.5px] text-ink-secondary placeholder:text-ink-disabled focus:outline-none disabled:cursor-not-allowed disabled:opacity-60"
                                            />
                                        </div>
                                    </div>

                                    {commitError && (
                                        <div
                                            role="alert"
                                            data-testid="git-commit-error"
                                            className="flex items-start gap-2 rounded-md border border-danger-border bg-danger-soft px-3 py-2 text-[12px] text-danger"
                                        >
                                            <AlertCircle
                                                className="mt-0.5 h-3.5 w-3.5 shrink-0"
                                                strokeWidth={1.75}
                                            />
                                            <span>{commitError}</span>
                                        </div>
                                    )}

                                    <div className="space-y-2 text-[12px] text-ink-muted">
                                        <div className="truncate">
                                            Committing as{' '}
                                            <span className="text-ink-secondary">
                                                {committer.name}
                                            </span>{' '}
                                            to{' '}
                                            <code className="font-mono text-[11.5px] font-medium text-ink">
                                                {summary.branch}
                                            </code>
                                        </div>

                                        <div className="flex flex-wrap items-center justify-between gap-2">
                                            {canCommit && canShowRemoteActions ? (
                                                <label
                                                    htmlFor="git-push-after-commit"
                                                    className={cn(
                                                        'inline-flex items-center gap-2 text-[12.5px] text-ink-secondary select-none',
                                                        authReady
                                                            ? 'cursor-pointer'
                                                            : 'cursor-not-allowed opacity-60',
                                                    )}
                                                >
                                                    <Checkbox
                                                        id="git-push-after-commit"
                                                        data-testid="git-push-after-commit"
                                                        checked={pushAfterCommit}
                                                        disabled={
                                                            !canCommit || committing || !authReady
                                                        }
                                                        onCheckedChange={(checked) =>
                                                            setPushAfterCommit(Boolean(checked))
                                                        }
                                                    />
                                                    <span>Push after commit</span>
                                                </label>
                                            ) : (
                                                <span />
                                            )}

                                            <span className="inline-flex shrink-0 items-center gap-1.5">
                                                <Kbd>⌘↵</Kbd>
                                                <span>to commit</span>
                                            </span>
                                        </div>
                                    </div>
                                </section>
                            </div>

                            {/* Right Column: File Diff Viewer (`frame:up1fxjped7`) */}
                            <section className="overflow-hidden rounded-xl border border-border bg-surface">
                                <div className="flex flex-wrap items-center justify-between gap-3 border-b border-border px-4 py-2.5">
                                    <div className="flex min-w-0 flex-1 items-center gap-2.5">
                                        {activeFile && (
                                            <span
                                                className={cn(
                                                    'grid h-5 w-5 shrink-0 place-items-center rounded-[4px] border font-mono text-[11px] font-semibold',
                                                    statusBadgeTone(activeFile.statusCode),
                                                )}
                                            >
                                                {activeFile.statusCode}
                                            </span>
                                        )}
                                        <code
                                            className="truncate font-mono text-[12.5px] font-medium text-ink"
                                            data-testid="git-active-diff-path"
                                        >
                                            {activeFile?.path ?? 'Select a file'}
                                        </code>
                                    </div>

                                    <div className="flex items-center gap-3">
                                        {isActiveBinary ? (
                                            <span
                                                data-testid="git-diff-binary-badge"
                                                className="rounded-xs border border-border bg-subtle px-1.5 py-0.5 font-mono text-[11px] font-medium text-ink-muted"
                                            >
                                                Binary
                                            </span>
                                        ) : (
                                            <>
                                                {(activeDiff || activeFile) && (
                                                    <div className="flex items-center gap-1.5 font-mono text-[12px] font-medium tabular-nums">
                                                        <span className="text-published">
                                                            +
                                                            {activeDiff?.additions ??
                                                                activeFile?.additions ??
                                                                0}
                                                        </span>
                                                        <span className="text-danger">
                                                            -
                                                            {activeDiff?.deletions ??
                                                                activeFile?.deletions ??
                                                                0}
                                                        </span>
                                                    </div>
                                                )}

                                                <div
                                                    role="group"
                                                    aria-label="Diff view layout"
                                                    className="inline-flex items-center rounded-md border border-border bg-subtle p-0.5 text-[12px]"
                                                >
                                                    <button
                                                        type="button"
                                                        onClick={() => setDiffMode('unified')}
                                                        aria-pressed={diffMode === 'unified'}
                                                        className={cn(
                                                            'inline-flex items-center gap-1 rounded-[4px] px-2 py-1 font-medium transition-colors cursor-pointer',
                                                            diffMode === 'unified'
                                                                ? 'bg-surface text-ink shadow-xs'
                                                                : 'text-ink-muted hover:text-ink',
                                                        )}
                                                    >
                                                        <Rows3 className="h-3 w-3" />
                                                        <span>Unified</span>
                                                    </button>
                                                    <button
                                                        type="button"
                                                        onClick={() => setDiffMode('split')}
                                                        aria-pressed={diffMode === 'split'}
                                                        className={cn(
                                                            'inline-flex items-center gap-1 rounded-[4px] px-2 py-1 font-medium transition-colors cursor-pointer',
                                                            diffMode === 'split'
                                                                ? 'bg-surface text-ink shadow-xs'
                                                                : 'text-ink-muted hover:text-ink',
                                                        )}
                                                    >
                                                        <Columns2 className="h-3 w-3" />
                                                        <span>Split</span>
                                                    </button>
                                                </div>
                                            </>
                                        )}
                                    </div>
                                </div>

                                {diffError ? (
                                    <div
                                        role="alert"
                                        className="flex items-center gap-2 px-5 py-8 text-[13px] text-danger"
                                    >
                                        <AlertCircle className="h-4 w-4 shrink-0" />
                                        <span>{diffError}</span>
                                    </div>
                                ) : activeDiff ? (
                                    renderDiffBody(activeDiff)
                                ) : diffLoadingPath === activePath ? (
                                    <DiffSkeleton />
                                ) : activePath === firstChangePath ? (
                                    <Deferred data="initialDiff" fallback={<DiffSkeleton />}>
                                        {initialDiff ? (
                                            renderDiffBody(initialDiff)
                                        ) : (
                                            <div className="px-6 py-10 text-center text-[12.5px] text-ink-muted">
                                                Select a changed file to inspect its diff.
                                            </div>
                                        )}
                                    </Deferred>
                                ) : (
                                    <div className="px-6 py-10 text-center text-[12.5px] text-ink-muted">
                                        Select a changed file to inspect its diff.
                                    </div>
                                )}
                            </section>
                        </div>
                    )}

                    {/* Recent Commits Log (Inertia Deferred + Live Prop) */}
                    {isGitActive && (
                        <section className="overflow-hidden rounded-xl border border-border bg-surface">
                            <div className="flex items-center justify-between border-b border-border px-5 py-3">
                                <div className="flex items-baseline gap-2">
                                    <h2 className="text-[13.5px] font-semibold text-ink">
                                        Recent commits
                                    </h2>
                                    <span className="text-[12px] text-ink-muted">
                                        on <code className="font-mono">{summary.branch}</code>
                                    </span>
                                </div>
                                {commits && commits.length > 0 && (
                                    <span className="text-[12px] text-ink-muted tabular-nums">
                                        {commits.length}{' '}
                                        {commits.length === 1 ? 'commit' : 'commits'}
                                    </span>
                                )}
                            </div>

                            {commits !== undefined ? (
                                renderCommitsTable(commits)
                            ) : (
                                <Deferred data="commits" fallback={<CommitsSkeleton />}>
                                    {renderCommitsTable(commits ?? [])}
                                </Deferred>
                            )}
                        </section>
                    )}

                    {/* Live Background Sync Activity (`frame:90bfqweucb`, `frame:sd4lldpdzn`) */}
                    {showSyncActivityCard && (
                        <section
                            data-testid="git-sync-activity-card"
                            className="overflow-hidden rounded-xl border border-border bg-surface"
                        >
                            <div className="flex items-center justify-between border-b border-border px-5 py-3">
                                <div className="flex items-baseline gap-2">
                                    <h2 className="text-[13.5px] font-semibold text-ink">
                                        Sync activity
                                    </h2>
                                    {syncRuns && syncRuns.length > 0 && (
                                        <span className="text-[12px] text-ink-muted tabular-nums">
                                            {syncRuns.length}{' '}
                                            {syncRuns.length === 1 ? 'run' : 'runs'}
                                        </span>
                                    )}
                                </div>

                                <div className="flex items-center gap-3">
                                    {canManageGit && gitSettingsUrl && (
                                        <Link
                                            href={gitSettingsUrl}
                                            data-testid="git-sync-settings-link"
                                            className="inline-flex items-center gap-1 text-[12px] font-medium text-ink-secondary transition-colors hover:text-ink"
                                        >
                                            <Settings className="h-3.5 w-3.5" strokeWidth={1.75} />
                                            <span>Settings</span>
                                        </Link>
                                    )}
                                    <span className="inline-flex items-center gap-1.5 text-[12px] font-medium text-ink-secondary">
                                        <span
                                            className="h-1.5 w-1.5 rounded-full bg-published"
                                            aria-hidden="true"
                                        />
                                        <span>Live</span>
                                    </span>
                                </div>
                            </div>

                            {workerHealth?.workerLikelyIdle && (
                                <div
                                    data-testid="git-worker-idle-banner"
                                    className="flex flex-wrap items-center gap-2 border-b border-border-row bg-canvas px-5 py-2.5 text-[12px] text-ink-muted"
                                >
                                    <span
                                        className="h-1.5 w-1.5 shrink-0 rounded-full bg-draft"
                                        aria-hidden="true"
                                    />
                                    <span>
                                        {workerHealth.hint ? (
                                            workerHealth.hint
                                        ) : (
                                            <>
                                                Queue worker idle? {workerHealth.queuedCount} sync{' '}
                                                {workerHealth.queuedCount === 1 ? 'job' : 'jobs'}{' '}
                                                queued — verify{' '}
                                                <code className="font-mono text-[11.5px] text-ink-secondary">
                                                    stoke queue:work --queue=default,workflows,webhooks,ai,git
                                                </code>
                                            </>
                                        )}
                                    </span>
                                </div>
                            )}

                            {syncRuns !== undefined ? (
                                renderSyncRunsTable(syncRuns)
                            ) : (
                                <Deferred data="syncRuns" fallback={<SyncRunsSkeleton />}>
                                    {renderSyncRunsTable(syncRuns ?? [])}
                                </Deferred>
                            )}
                        </section>
                    )}
                </div>
            </StudioLayout>
        </>
    );
}
