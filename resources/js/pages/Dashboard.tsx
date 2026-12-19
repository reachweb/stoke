import * as React from 'react';
import { Head, Link, router, usePage } from '@inertiajs/react';
import {
    AlertTriangle,
    ArrowRight,
    CheckCircle2,
    File,
    FileText,
    GitCommitHorizontal,
    Layers,
    Plus,
    RefreshCw,
} from 'lucide-react';
import { McpBadge, StatusChip } from '@/components/studio/StatusChip';
import { Button } from '@/components/ui/button';
import { StudioLayout } from '@/layouts/StudioLayout';
import type { SharedPageProps } from '@/types/inertia';

export interface DashboardEntryItem {
    id: string;
    title: string;
    collection: string;
    collectionTitle: string;
    status: string;
    authorName?: string | null;
    authorInitials?: string | null;
    updatedLabel: string;
    url: string;
}

export interface DashboardReviewItem {
    id: number;
    entryId: string;
    title: string;
    collectionTitle: string;
    isMcp: boolean;
    mcpLabel?: string | null;
    actorSummary: string;
    updatedLabel: string;
    url: string;
}

export interface DashboardHealthSummary {
    errors: number;
    warnings: number;
    brokenLinks: number;
    branch: string;
    checkedLabel: string;
}

export interface DashboardQuickCreateItem {
    handle: string;
    label: string;
    icon: 'article' | 'page' | 'changelog' | 'default';
    url: string;
}

export interface DashboardProps {
    greeting?: string;
    dateLabel?: string;
    subtitle?: string;
    quickCreate?: DashboardQuickCreateItem[];
    health?: DashboardHealthSummary;
    continueWriting?: DashboardEntryItem[];
    recentlyPublished?: DashboardEntryItem[];
    waitingForReview?: DashboardReviewItem[];
    version?: string;
    environment?: string;
}

function QuickCreateIcon({ icon }: { icon: DashboardQuickCreateItem['icon'] }) {
    switch (icon) {
        case 'article':
            return <FileText className="h-4 w-4" strokeWidth={1.75} aria-hidden="true" />;
        case 'page':
            return <File className="h-4 w-4" strokeWidth={1.75} aria-hidden="true" />;
        case 'changelog':
            return (
                <GitCommitHorizontal
                    className="h-4 w-4"
                    strokeWidth={1.75}
                    aria-hidden="true"
                />
            );
        default:
            return <Layers className="h-4 w-4" strokeWidth={1.75} aria-hidden="true" />;
    }
}

function defaultGreeting(name?: string | null): string {
    const first = name?.trim().split(/\s+/)[0];
    const hour = new Date().getHours();
    const salutation =
        hour < 12 ? 'Good morning' : hour < 18 ? 'Good afternoon' : 'Good evening';
    return first ? `${salutation}, ${first}` : `${salutation}`;
}

function defaultDateLabel(): string {
    return new Intl.DateTimeFormat('en-US', {
        weekday: 'long',
        month: 'long',
        day: 'numeric',
    })
        .format(new Date())
        .toUpperCase();
}

/**
 * Control Panel Home Overview (`T4.2`) matching Paraframe `frame:tviegys4kj`:
 * - Calm greeting header + Quick-Create buttons (no marketing KPI charts)
 * - Project Health strip (`stoke validate` summary + `View report` + `Run validate`)
 * - Asymmetric 2-column grid (`1.65fr / 1fr`): `Continue writing`, `Recently published`,
 *   and `Waiting for you` review panel with AI Violet `MCP Draft` badge and Inbox link
 */
export default function Dashboard({
    greeting,
    dateLabel,
    subtitle,
    quickCreate = [],
    health,
    continueWriting = [],
    recentlyPublished = [],
    waitingForReview = [],
}: DashboardProps) {
    const page = usePage<SharedPageProps>();
    const cpPrefix = page.props.brand?.cpPrefix || '/cp';
    const user = page.props.auth?.user;
    const aiPendingCount = page.props.aiPendingCount ?? waitingForReview.length;
    const navCollections = page.props.nav?.collections ?? [];

    const [validating, setValidating] = React.useState(false);

    const resolvedGreeting = greeting ?? defaultGreeting(user?.name);
    const resolvedDate = dateLabel ?? defaultDateLabel();
    const resolvedHealth: DashboardHealthSummary = health ?? {
        errors: 0,
        warnings: 0,
        brokenLinks: 0,
        branch: page.props.nav?.git?.branch ?? 'main',
        checkedLabel: 'just now',
    };

    const resolvedQuickCreate: DashboardQuickCreateItem[] =
        quickCreate.length > 0
            ? quickCreate
            : navCollections.slice(0, 3).map((col) => {
                  const icon =
                      col.handle === 'articles'
                          ? 'article'
                          : col.handle === 'pages'
                            ? 'page'
                            : col.handle === 'changelog'
                              ? 'changelog'
                              : 'default';
                  const singular = col.title.endsWith('s') ? col.title.slice(0, -1) : col.title;
                  return {
                      handle: col.handle,
                      label: col.handle === 'changelog' ? 'Changelog entry' : singular,
                      icon,
                      url: `${cpPrefix}/collections/${col.handle}/create`,
                  };
              });

    const pendingCount = waitingForReview.length;
    const resolvedSubtitle =
        subtitle ??
        (pendingCount > 0 || resolvedHealth.warnings > 0 || resolvedHealth.errors > 0
            ? `${pendingCount} ${pendingCount === 1 ? 'entry is' : 'entries are'} waiting for review, and the last validate run found ${resolvedHealth.warnings} ${resolvedHealth.warnings === 1 ? 'warning' : 'warnings'}.`
            : 'Everything is published, validated, and in sync.');

    const hasHealthIssues =
        resolvedHealth.errors > 0 || resolvedHealth.warnings > 0 || resolvedHealth.brokenLinks > 0;

    const allEntriesHref =
        navCollections.length > 0
            ? `${cpPrefix}/collections/${navCollections[0].handle}`
            : `${cpPrefix}/collections`;

    const handleRunValidate = (): void => {
        setValidating(true);
        router.reload({
            only: ['health'],
            onFinish: () => setValidating(false),
        });
    };

    return (
        <StudioLayout breadcrumbs={[{ label: 'Home' }]} activeSection="home">
            <Head title="Home" />

            {/* Header Row */}
            <section
                id="home-header"
                className="mb-6 flex flex-col gap-4 lg:flex-row lg:items-end"
            >
                <div className="min-w-0">
                    <div className="mb-1.5 text-[11px] font-medium uppercase leading-4 tracking-[0.6px] text-ink-muted">
                        {resolvedDate}
                    </div>
                    <h1 className="text-[30px] font-semibold leading-9 tracking-[-0.75px] text-ink">
                        {resolvedGreeting}
                    </h1>
                    <p className="mt-2 text-sm text-ink-secondary">{resolvedSubtitle}</p>
                </div>

                {resolvedQuickCreate.length > 0 && (() => {
                    const [primary, ...secondary] = resolvedQuickCreate;
                    return (
                        <div className="flex flex-wrap items-center gap-2 lg:ml-auto">
                            {secondary.map((item) => (
                                <Button key={item.handle} variant="ghost" asChild>
                                    <Link href={item.url}>
                                        <QuickCreateIcon icon={item.icon} />
                                        <span>New {item.label}</span>
                                    </Link>
                                </Button>
                            ))}
                            <Button key={primary.handle} asChild>
                                <Link href={primary.url}>
                                    <Plus className="h-4 w-4" strokeWidth={2} aria-hidden="true" />
                                    <span>New {primary.label}</span>
                                </Link>
                            </Button>
                        </div>
                    );
                })()}
            </section>

            {/* Project Health Strip */}
            <section
                id="project-health"
                aria-label="Project health"
                className="mb-6 flex min-h-[56px] flex-wrap items-center gap-3.5 rounded-lg border border-border bg-surface py-2.5 pl-4 pr-2.5 shadow-sm"
            >
                <span
                    className={
                        hasHealthIssues
                            ? 'grid h-7 w-7 shrink-0 place-items-center rounded-sm border border-warning-border bg-warning-soft text-draft'
                            : 'grid h-7 w-7 shrink-0 place-items-center rounded-sm border border-border bg-published-soft text-published'
                    }
                    aria-hidden="true"
                >
                    {hasHealthIssues ? (
                        <AlertTriangle className="h-4 w-4" strokeWidth={1.75} />
                    ) : (
                        <CheckCircle2 className="h-4 w-4" strokeWidth={1.75} />
                    )}
                </span>

                <span className="text-sm font-semibold text-ink">Project health</span>

                <span className="font-mono text-[12.5px] text-ink-secondary tabular-nums">
                    <span className={resolvedHealth.errors > 0 ? 'text-danger' : undefined}>
                        {resolvedHealth.errors} {resolvedHealth.errors === 1 ? 'error' : 'errors'}
                    </span>
                    {' · '}
                    <span className={resolvedHealth.warnings > 0 ? 'text-draft' : undefined}>
                        {resolvedHealth.warnings}{' '}
                        {resolvedHealth.warnings === 1 ? 'warning' : 'warnings'}
                    </span>
                    {' · '}
                    <span className={resolvedHealth.brokenLinks > 0 ? 'text-draft' : undefined}>
                        {resolvedHealth.brokenLinks}{' '}
                        {resolvedHealth.brokenLinks === 1 ? 'broken link' : 'broken links'}
                    </span>
                </span>

                <span className="text-[12.5px] text-ink-muted">
                    · stoke validate on {resolvedHealth.branch}, {resolvedHealth.checkedLabel}
                </span>

                <div className="ml-auto flex items-center gap-2">
                    <Button variant="ghost" size="sm" asChild>
                        <Link href={`${cpPrefix}/settings`}>View report</Link>
                    </Button>
                    <Button
                        variant="outline"
                        size="sm"
                        onClick={handleRunValidate}
                        disabled={validating}
                    >
                        <RefreshCw
                            className={`h-3.5 w-3.5 ${validating ? 'animate-spin' : ''}`}
                            strokeWidth={1.75}
                            aria-hidden="true"
                        />
                        <span>Run validate</span>
                    </Button>
                </div>
            </section>

            {/* Asymmetric Two-Column Overview Grid */}
            <div className="grid grid-cols-1 items-start gap-6 lg:grid-cols-[minmax(0,1.65fr)_minmax(0,1fr)]">
                <div className="flex min-w-0 flex-col gap-6">
                    {/* Continue Writing Card */}
                    <section
                        id="continue-writing"
                        className="overflow-hidden rounded-lg border border-border bg-surface shadow-sm"
                    >
                        <div className="flex h-12 items-center gap-2 border-b border-border px-4">
                            <h2 className="text-sm font-semibold text-ink">Continue writing</h2>
                            <span className="text-xs text-ink-muted">Your last edits</span>
                        </div>

                        {continueWriting.length === 0 ? (
                            <div className="flex flex-col items-center justify-center px-6 py-10 text-center">
                                <FileText
                                    className="mb-3 h-5 w-5 text-ink-muted"
                                    strokeWidth={1.5}
                                    aria-hidden="true"
                                />
                                <p className="mb-4 text-sm text-ink-secondary">
                                    No entries have been edited yet.
                                </p>
                                {resolvedQuickCreate[0] && (
                                    <Button size="sm" asChild>
                                        <Link href={resolvedQuickCreate[0].url}>
                                            Create {resolvedQuickCreate[0].label}
                                        </Link>
                                    </Button>
                                )}
                            </div>
                        ) : (
                            <div className="overflow-x-auto">
                                <table className="w-full table-fixed border-collapse text-[13px]">
                                    <colgroup>
                                        <col />
                                        <col className="w-[120px]" />
                                        <col className="w-[128px]" />
                                        <col className="w-[120px]" />
                                    </colgroup>
                                    <tbody>
                                        {continueWriting.map((entry) => (
                                            <tr
                                                key={entry.id}
                                                className="border-b border-border-row transition-colors last:border-b-0 hover:bg-interactive-hover/60"
                                            >
                                                <td className="h-[var(--row-height-compact)] truncate pl-4 pr-3">
                                                    <Link
                                                        href={entry.url}
                                                        className="block truncate font-medium text-ink underline-offset-2 hover:underline hover:decoration-signal-strong"
                                                    >
                                                        {entry.title}
                                                    </Link>
                                                </td>
                                                <td className="h-[var(--row-height-compact)] truncate px-3 text-ink-secondary">
                                                    {entry.collectionTitle}
                                                </td>
                                                <td className="h-[var(--row-height-compact)] px-3">
                                                    <StatusChip status={entry.status} />
                                                </td>
                                                <td className="h-[var(--row-height-compact)] pl-3 pr-4 text-right font-mono text-xs text-ink-muted tabular-nums">
                                                    {entry.updatedLabel}
                                                </td>
                                            </tr>
                                        ))}
                                    </tbody>
                                </table>
                            </div>
                        )}
                    </section>

                    {/* Recently Published Card */}
                    <section
                        id="recently-published"
                        className="overflow-hidden rounded-lg border border-border bg-surface shadow-sm"
                    >
                        <div className="flex h-12 items-center gap-2 border-b border-border px-4">
                            <h2 className="text-sm font-semibold text-ink">Recently published</h2>
                            <Link
                                href={allEntriesHref}
                                className="ml-auto inline-flex items-center gap-1 text-[13px] font-medium text-ink-secondary transition-colors hover:text-ink"
                            >
                                <span>All entries</span>
                                <ArrowRight className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />
                            </Link>
                        </div>

                        {recentlyPublished.length === 0 ? (
                            <div className="flex flex-col items-center justify-center px-6 py-10 text-center">
                                <CheckCircle2
                                    className="mb-3 h-5 w-5 text-ink-muted"
                                    strokeWidth={1.5}
                                    aria-hidden="true"
                                />
                                <p className="text-sm text-ink-secondary">
                                    Published entries will appear here once live.
                                </p>
                            </div>
                        ) : (
                            <div className="overflow-x-auto">
                                <table className="w-full table-fixed border-collapse text-[13px]">
                                    <colgroup>
                                        <col />
                                        <col className="w-[120px]" />
                                        <col className="w-[170px]" />
                                        <col className="w-[120px]" />
                                    </colgroup>
                                    <tbody>
                                        {recentlyPublished.map((entry) => (
                                            <tr
                                                key={entry.id}
                                                className="border-b border-border-row transition-colors last:border-b-0 hover:bg-interactive-hover/60"
                                            >
                                                <td className="h-[var(--row-height-compact)] truncate pl-4 pr-3">
                                                    <Link
                                                        href={entry.url}
                                                        className="block truncate font-medium text-ink underline-offset-2 hover:underline hover:decoration-signal-strong"
                                                    >
                                                        {entry.title}
                                                    </Link>
                                                </td>
                                                <td className="h-[var(--row-height-compact)] truncate px-3 text-ink-secondary">
                                                    {entry.collectionTitle}
                                                </td>
                                                <td className="h-[var(--row-height-compact)] px-3">
                                                    <div className="flex items-center gap-2 text-ink">
                                                        <span
                                                            className="grid h-[22px] w-[22px] shrink-0 place-items-center rounded-full border border-border bg-subtle text-[10px] font-semibold text-ink-secondary"
                                                            aria-hidden="true"
                                                        >
                                                            {entry.authorInitials ?? 'ST'}
                                                        </span>
                                                        <span className="truncate">
                                                            {entry.authorName ?? 'Editorial'}
                                                        </span>
                                                    </div>
                                                </td>
                                                <td className="h-[var(--row-height-compact)] pl-3 pr-4 text-right font-mono text-xs text-ink-muted tabular-nums">
                                                    {entry.updatedLabel}
                                                </td>
                                            </tr>
                                        ))}
                                    </tbody>
                                </table>
                            </div>
                        )}
                    </section>
                </div>

                {/* Right Column: Waiting for You */}
                <div className="flex min-w-0 flex-col gap-6">
                    <section
                        id="waiting-for-you"
                        className="overflow-hidden rounded-lg border border-border bg-surface shadow-sm"
                    >
                        <div className="flex h-12 items-center gap-2 border-b border-border px-4">
                            <h2 className="text-sm font-semibold text-ink">Waiting for you</h2>
                            <span className="text-xs text-ink-muted tabular-nums">
                                {waitingForReview.length} held for review
                            </span>
                        </div>

                        {waitingForReview.length === 0 ? (
                            <div className="flex flex-col items-center justify-center px-6 py-10 text-center">
                                <CheckCircle2
                                    className="mb-3 h-5 w-5 text-published"
                                    strokeWidth={1.5}
                                    aria-hidden="true"
                                />
                                <p className="text-sm text-ink-secondary">
                                    Nothing is waiting for review right now.
                                </p>
                            </div>
                        ) : (
                            <ul className="divide-y divide-border-row">
                                {waitingForReview.map((item) => (
                                    <li
                                        key={item.id}
                                        className="flex flex-col gap-1 px-4 pb-3.5 pt-3 leading-5"
                                    >
                                        <div className="flex items-center gap-2">
                                            <Link
                                                href={item.url}
                                                className="min-w-0 flex-1 truncate text-[13.5px] font-medium text-ink underline-offset-2 hover:underline hover:decoration-signal-strong"
                                            >
                                                {item.title}
                                            </Link>
                                            {item.isMcp ? (
                                                <McpBadge label={item.mcpLabel ?? 'MCP Draft'} />
                                            ) : (
                                                <StatusChip status="in_review" />
                                            )}
                                        </div>

                                        <div className="flex items-center gap-1.5 text-[12.5px] text-ink-muted">
                                            <span className="truncate">{item.actorSummary}</span>
                                            <span className="ml-auto shrink-0 font-mono text-xs tabular-nums">
                                                {item.updatedLabel}
                                            </span>
                                        </div>

                                        {item.isMcp && (
                                            <div className="pt-0.5 text-[12.5px]">
                                                <Link
                                                    href={`${cpPrefix}/ai-inbox`}
                                                    className="inline-flex items-center gap-1 font-medium text-ai hover:underline"
                                                >
                                                    <span>Review in AI / MCP Inbox</span>
                                                    <ArrowRight
                                                        className="h-[13px] w-[13px]"
                                                        strokeWidth={1.75}
                                                        aria-hidden="true"
                                                    />
                                                </Link>
                                            </div>
                                        )}
                                    </li>
                                ))}
                            </ul>
                        )}

                        <Link
                            href={`${cpPrefix}/ai-inbox`}
                            className="flex h-11 items-center gap-2 border-t border-border bg-canvas px-4 text-[13px] font-medium text-ink-secondary transition-colors hover:bg-subtle hover:text-ink"
                        >
                            <span>Open AI / MCP Inbox</span>
                            {aiPendingCount > 0 && (
                                <span className="grid h-[18px] min-w-[20px] place-items-center rounded-full bg-ai px-1.5 text-[11px] font-semibold text-on-ai tabular-nums">
                                    {aiPendingCount}
                                </span>
                            )}
                            <ArrowRight
                                className="ml-auto h-3.5 w-3.5 text-ink-muted"
                                strokeWidth={1.75}
                                aria-hidden="true"
                            />
                        </Link>
                    </section>
                </div>
            </div>
        </StudioLayout>
    );
}
