import * as React from 'react';
import { Deferred, Head, router, usePage } from '@inertiajs/react';
import {
    AlertCircle,
    ArrowDown,
    ArrowUp,
    CheckCircle2,
    Columns2,
    FileCode2,
    GitBranch,
    GitCommitHorizontal,
    Loader2,
    RefreshCw,
    Rows3,
} from 'lucide-react';
import { AiIcon } from '@/components/icons/AiIcon';
import { toast } from 'sonner';
import { Button } from '@/components/ui/button';
import { Checkbox } from '@/components/ui/checkbox';
import { Kbd } from '@/components/ui/kbd';
import { StudioLayout } from '@/layouts/StudioLayout';
import { buildJsonHeaders, cpFetch } from '@/lib/csrf';
import { cn } from '@/lib/utils';
import type { SharedPageProps } from '@/types/inertia';

export interface GitSummaryDto {
    isRepo: boolean;
    enabled: boolean;
    autoCommit: boolean;
    branch: string;
    detached: boolean;
    unborn: boolean;
    ahead: number;
    behind: number;
    hasUpstream: boolean;
    changedCount: number;
    lastCommitAt: string | null;
    lastCommitRelative: string | null;
    lastCommitAuthor: string | null;
    syncedLabel: string;
}

export interface GitChangedFileDto {
    path: string;
    dirPath: string;
    fileName: string;
    status: 'added' | 'modified' | 'deleted' | 'renamed';
    statusCode: string;
    category: string;
    categoryLabel: string;
    staged: boolean;
    unstaged: boolean;
    additions: number;
    deletions: number;
    isBinary: boolean;
    byMcp: boolean;
    mcpActor: string | null;
}

export interface DiffLineDto {
    kind: 'context' | 'added' | 'removed';
    oldLine: number | null;
    newLine: number | null;
    content: string;
}

export interface DiffHunkDto {
    header: string;
    oldStart: number;
    oldLines: number;
    newStart: number;
    newLines: number;
    lines: DiffLineDto[];
}

export interface FileDiffDto {
    path: string;
    status: 'added' | 'modified' | 'deleted' | 'renamed';
    statusCode: string;
    isBinary: boolean;
    truncated: boolean;
    additions: number;
    deletions: number;
    hunks: DiffHunkDto[];
    unified: string;
}

export interface GitCommitRowDto {
    hash: string;
    shortHash: string;
    summary: string;
    body: string | null;
    authorName: string;
    authorEmail: string;
    authorInitials: string;
    committedAt: string;
    committedRelative: string;
    isUnpushed: boolean;
    isMcp: boolean;
    changedFiles: string[];
}

export interface GitCommitterDto {
    name: string;
    email: string;
    initials: string;
}

export interface GitIndexPayload {
    summary: GitSummaryDto;
    changes: GitChangedFileDto[];
    initialDiff?: FileDiffDto | null;
    commits?: GitCommitRowDto[];
    suggestedCommitMessage: string;
    committer: GitCommitterDto;
    canCommit: boolean;
    commitUrl: string;
    diffUrl: string;
}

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

/**
 * Control Panel Git Status, Diff & Safe Commit Viewer (`T5.6`, Paraframe `frame:up1fxjped7`).
 *
 * Uses pure-Rust `gix` reads and hardened non-interactive `git` CLI commits scoped strictly to
 * allowlisted flat-file directories (`content/`, `blueprints/`, `fieldsets/`, `blocks/`,
 * `templates/`, `config/`, plus the configured local media folder when `git.track_media` is on).
 * Heavy initial diff and commit history use Inertia deferred props.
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
        commitUrl,
        diffUrl,
    } = props;

    const [selectedPaths, setSelectedPaths] = React.useState<string[]>(() =>
        changes.map((c) => c.path),
    );
    const [activePath, setActivePath] = React.useState<string | null>(
        () => changes[0]?.path ?? null,
    );
    const [diffMode, setDiffMode] = React.useState<DiffLayoutMode>('unified');
    const [commitSummary, setCommitSummary] = React.useState<string>(suggestedCommitMessage);
    const [commitDescription, setCommitDescription] = React.useState<string>('');
    const [committing, setCommitting] = React.useState(false);
    const [refreshing, setRefreshing] = React.useState(false);
    const [commitError, setCommitError] = React.useState<string | null>(null);

    const [diffCache, setDiffCache] = React.useState<Record<string, FileDiffDto>>(() =>
        initialDiff ? { [initialDiff.path]: initialDiff } : {},
    );
    const [diffLoadingPath, setDiffLoadingPath] = React.useState<string | null>(null);
    const [diffError, setDiffError] = React.useState<string | null>(null);

    // Sync selection and initial commit summary whenever server changes refresh.
    const changesSignature = React.useMemo(
        () => changes.map((c) => `${c.path}:${c.statusCode}:${c.additions}:${c.deletions}`).join('|'),
        [changes],
    );

    React.useEffect(() => {
        const nextPaths = changes.map((c) => c.path);
        setSelectedPaths(nextPaths);
        setActivePath((prev) =>
            prev && nextPaths.includes(prev) ? prev : (nextPaths[0] ?? null),
        );
        setDiffCache(initialDiff ? { [initialDiff.path]: initialDiff } : {});
        setDiffError(null);
        setCommitSummary((prev) => (prev.trim().length === 0 ? suggestedCommitMessage : prev));
    }, [changesSignature, suggestedCommitMessage]); // eslint-disable-line react-hooks/exhaustive-deps

    // Hydrate cache when deferred `initialDiff` arrives.
    React.useEffect(() => {
        if (initialDiff) {
            setDiffCache((prev) => ({ ...prev, [initialDiff.path]: initialDiff }));
        }
    }, [initialDiff]);

    const firstChangePath = changes[0]?.path ?? null;

    // On-demand diff fetch when selecting any file whose diff is not yet cached.
    React.useEffect(() => {
        if (!summary.isRepo || !activePath) {
            return;
        }
        if (diffCache[activePath]) {
            setDiffError(null);
            return;
        }
        // Let Inertia's deferred `initialDiff` hydrate the first file on initial load.
        if (activePath === firstChangePath && initialDiff === undefined) {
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
    }, [activePath, diffCache, diffUrl, firstChangePath, initialDiff, summary.isRepo]);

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
        (activePath && initialDiff?.path === activePath ? initialDiff : null);

    const canSubmitCommit =
        summary.isRepo &&
        canCommit &&
        !committing &&
        selectedPaths.length > 0 &&
        commitSummary.trim().length > 0;

    const handleRefresh = () => {
        if (refreshing) return;
        setRefreshing(true);
        router.reload({
            onFinish: () => setRefreshing(false),
        });
    };

    const handleCommit = React.useCallback(async () => {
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

        try {
            const resp = await cpFetch(commitUrl, {
                method: 'POST',
                credentials: 'same-origin',
                headers: buildJsonHeaders(),
                body: JSON.stringify({
                    paths: selectedPaths,
                    message: commitSummary.trim(),
                    description: commitDescription.trim() || null,
                }),
            });

            const body = (await resp.json().catch(() => ({}))) as {
                ok?: boolean;
                message?: string;
                errors?: Record<string, string>;
            };

            if (!resp.ok || !body.ok) {
                const errMsg =
                    body.message ||
                    Object.values(body.errors ?? {})[0] ||
                    `Commit failed (HTTP ${resp.status}).`;
                setCommitError(errMsg);
                toast.error(errMsg);
                return;
            }

            toast.success(body.message || 'Committed changes cleanly.');
            setCommitSummary('');
            setCommitDescription('');
            setCommitError(null);
            router.reload();
        } catch {
            const msg = 'Network error while committing changes.';
            setCommitError(msg);
            toast.error(msg);
        } finally {
            setCommitting(false);
        }
    }, [canCommit, commitDescription, commitSummary, commitUrl, committing, selectedPaths]);

    const handleCommitKeyDown = (event: React.KeyboardEvent<HTMLTextAreaElement>) => {
        if ((event.metaKey || event.ctrlKey) && event.key === 'Enter') {
            event.preventDefault();
            if (canSubmitCommit) {
                void handleCommit();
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

    const commitCountLabel =
        selectedPaths.length === 1
            ? 'Commit 1 change'
            : `Commit ${selectedPaths.length} changes`;

    return (
        <>
            <Head title="Git" />

            <StudioLayout activeSection="git" breadcrumbs={[{ label: 'Git' }]}>
                <div className="mx-auto max-w-[1280px] space-y-5">
                    {/* Header (`frame:up1fxjped7`) */}
                    <header className="flex flex-wrap items-end justify-between gap-4">
                        <div className="space-y-1.5">
                            <div className="text-[11px] font-medium uppercase tracking-[0.08em] text-ink-muted">
                                Version Control
                            </div>
                            <h1 className="text-[24px] font-semibold tracking-[-0.02em] text-ink leading-tight">
                                Git
                            </h1>
                            {(summary.isRepo || summary.autoCommit) && (
                                <div className="flex flex-wrap items-center gap-x-2.5 gap-y-1 pt-0.5 text-[12.5px] text-ink-secondary">
                                    {summary.isRepo && (
                                        <span className="inline-flex items-center gap-1.5 rounded-sm border border-border bg-surface px-2 py-0.5 font-mono text-[12px] font-medium text-ink">
                                            <GitBranch
                                                className="h-3.5 w-3.5 text-signal-strong"
                                                strokeWidth={1.75}
                                                aria-hidden="true"
                                            />
                                            <span>{summary.branch}</span>
                                        </span>
                                    )}

                                    {summary.isRepo && summary.ahead > 0 && (
                                        <span className="inline-flex items-center gap-1 tabular-nums text-ink-secondary">
                                            <ArrowUp className="h-3.5 w-3.5 text-ink-muted" />
                                            <span>{summary.ahead} ahead of origin</span>
                                        </span>
                                    )}

                                    {summary.isRepo && summary.behind > 0 && (
                                        <span className="inline-flex items-center gap-1 tabular-nums text-ink-secondary">
                                            <ArrowDown className="h-3.5 w-3.5 text-ink-muted" />
                                            <span>{summary.behind} behind origin</span>
                                        </span>
                                    )}

                                    {summary.isRepo && summary.lastCommitRelative && (
                                        <span className="text-ink-muted">
                                            · Last committed {summary.lastCommitRelative}
                                            {summary.lastCommitAuthor
                                                ? ` by ${summary.lastCommitAuthor}`
                                                : ''}
                                        </span>
                                    )}

                                    {summary.autoCommit && (
                                        <span className="inline-flex items-center rounded-sm border border-border bg-subtle px-1.5 py-0.5 text-[11px] font-medium text-ink-secondary">
                                            Auto-commit enabled
                                        </span>
                                    )}
                                </div>
                            )}
                        </div>

                        <div className="flex items-center gap-2">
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

                            {summary.isRepo && changes.length > 0 && (
                                <Button
                                    type="button"
                                    size="sm"
                                    disabled={!canSubmitCommit}
                                    onClick={() => void handleCommit()}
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
                            )}
                        </div>
                    </header>

                    {/* Non-Git Workspace Empty State */}
                    {!summary.isRepo && (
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
                                    to enable status, diffing, and commits from Stoke.
                                </p>
                            </div>
                        </section>
                    )}

                    {/* Clean Working Tree Empty State */}
                    {summary.isRepo && changes.length === 0 && (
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
                    {summary.isRepo && changes.length > 0 && (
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

                                {/* Commit Message Composer (`frame:up1fxjped7`) */}
                                <section className="rounded-xl border border-border bg-surface p-4 space-y-3">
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

                                    <div className="flex flex-wrap items-center justify-between gap-2 text-[12px] text-ink-muted">
                                        <span className="truncate">
                                            Committing as{' '}
                                            <span className="text-ink-secondary">
                                                {committer.name}
                                            </span>{' '}
                                            to{' '}
                                            <code className="font-mono text-[11.5px] font-medium text-ink">
                                                {summary.branch}
                                            </code>
                                        </span>
                                        <span className="inline-flex items-center gap-1.5 shrink-0">
                                            <Kbd>⌘↵</Kbd>
                                            <span>to commit</span>
                                        </span>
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

                    {/* Recent Commits Log (Inertia Deferred Prop) */}
                    {summary.isRepo && (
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
                </div>
            </StudioLayout>
        </>
    );
}
