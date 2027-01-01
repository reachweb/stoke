import * as React from 'react';
import { Link, usePage } from '@inertiajs/react';
import {
    ChevronRight,
    CircleDot,
    Clock,
    ExternalLink,
    Loader2,
    Lock,
    Menu,
    Search,
} from 'lucide-react';
import { Button } from '@/components/ui/button';
import { Kbd } from '@/components/ui/kbd';
import type { StudioTopBarHelpers } from '@/layouts/StudioLayout';
import { sanitizeRelativeCpPrefix } from '@/lib/csrf';
import { cn } from '@/lib/utils';
import type { FormWorkspaceHeaderDto } from '@/types/forms';
import type { SharedPageProps } from '@/types/inertia';

export type FormWorkspaceTab = 'builder' | 'connect' | 'settings' | 'submissions';

export interface FormWorkspaceHeaderProps {
    workspace: FormWorkspaceHeaderDto;
    activeTab: FormWorkspaceTab;
    helpers: StudioTopBarHelpers;
    /** When provided, renders the Ink/Bone `Save ⌘S` button (Builder, Connect, Settings). Omitted on Submissions (`F9`). */
    onSave?: () => void;
    saving?: boolean;
    dirty?: boolean;
    saveLabel?: string;
    /** Optional right-side mobile action override (e.g. Export icon button on `F12` mobile Submissions). */
    mobileRightAction?: React.ReactNode;
}

export function FormStatusBadge({ status }: { status: string }) {
    if (status === 'open') {
        return (
            <span className="inline-flex items-center gap-1 text-[12px] font-medium text-published">
                <CircleDot className="h-3.5 w-3.5 shrink-0" strokeWidth={1.75} aria-hidden="true" />
                <span>Open</span>
            </span>
        );
    }
    if (status === 'scheduled') {
        return (
            <span className="inline-flex items-center gap-1 text-[12px] font-medium text-scheduled">
                <Clock className="h-3.5 w-3.5 shrink-0" strokeWidth={1.75} aria-hidden="true" />
                <span>Scheduled</span>
            </span>
        );
    }
    const label = status === 'limit_reached' ? 'Limit reached' : 'Closed';
    return (
        <span className="inline-flex items-center gap-1 text-[12px] font-medium text-ink-muted">
            <Lock className="h-3.5 w-3.5 shrink-0" strokeWidth={1.75} aria-hidden="true" />
            <span>{label}</span>
        </span>
    );
}

/**
 * Shared 52px Form Workspace top bar matching Paraframe `F4`–`F11`:
 * `Forms > Contact [Open] | Builder  Connect  Settings  Submissions 48 | [⌘K] [Preview /f/contact ↗] [Save ⌘S] [Avatar]`
 */
export function FormWorkspaceHeader({
    workspace,
    activeTab,
    helpers,
    onSave,
    saving = false,
    dirty = false,
    saveLabel = 'Save',
    mobileRightAction,
}: FormWorkspaceHeaderProps) {
    const page = usePage<SharedPageProps>();
    const cpPrefix = sanitizeRelativeCpPrefix(page.props.brand?.cpPrefix ?? '/cp');
    const base = `${cpPrefix}/forms/${workspace.handle}`;

    const tabs: Array<{
        key: FormWorkspaceTab;
        label: string;
        href: string;
        count?: number;
        hidden?: boolean;
    }> = [
        { key: 'builder', label: 'Builder', href: `${base}/builder` },
        { key: 'connect', label: 'Connect', href: `${base}/connect` },
        { key: 'settings', label: 'Settings', href: `${base}/settings` },
        {
            key: 'submissions',
            label: 'Submissions',
            href: `${base}/submissions`,
            count: workspace.submissionsCount,
            hidden: !workspace.canViewSubmissions,
        },
    ];

    const activeTabLabel =
        tabs.find((t) => t.key === activeTab)?.label ?? 'Builder';

    return (
        <header className="sticky top-0 z-30 flex h-[var(--topbar-height)] shrink-0 items-center justify-between gap-3 border-b border-border bg-surface px-3 lg:px-5">
            {/* Mobile compact header (`F12`: hamburger + `Contact · Submissions` + optional action) */}
            <div className="flex min-w-0 flex-1 items-center gap-2 lg:hidden">
                <button
                    type="button"
                    onClick={helpers.openMobileNav}
                    aria-label="Open navigation"
                    className="grid h-8 w-8 shrink-0 place-items-center rounded-md text-ink-secondary hover:bg-interactive-hover hover:text-ink"
                >
                    <Menu className="h-4 w-4" strokeWidth={1.75} />
                </button>
                <div className="flex min-w-0 items-center gap-1.5 truncate text-[14px]">
                    <Link
                        href={`${cpPrefix}/forms`}
                        className="truncate font-semibold text-ink hover:underline"
                    >
                        {workspace.title}
                    </Link>
                    <span className="text-ink-muted" aria-hidden="true">
                        ·
                    </span>
                    <span className="truncate font-normal text-ink-muted">{activeTabLabel}</span>
                </div>
            </div>

            <div className="flex shrink-0 lg:hidden">{helpers.viewSiteLink}</div>

            {mobileRightAction ? (
                <div className="flex shrink-0 items-center gap-1.5 lg:hidden">
                    {mobileRightAction}
                </div>
            ) : onSave && workspace.canManage ? (
                <div className="flex shrink-0 items-center gap-1.5 lg:hidden">
                    <Button size="sm" onClick={onSave} disabled={saving}>
                        {saving && <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />}
                        {saveLabel}
                    </Button>
                </div>
            ) : null}

            {/* Desktop single-row Form Workspace bar (`F4`–`F11`) */}
            <div className="hidden min-w-0 flex-1 items-center gap-4 lg:flex">
                <nav aria-label="Breadcrumb" className="flex shrink-0 items-center gap-1.5 text-[13px]">
                    <Link
                        href={`${cpPrefix}/forms`}
                        className="text-ink-muted transition-colors hover:text-ink"
                    >
                        Forms
                    </Link>
                    <ChevronRight className="h-3.5 w-3.5 text-ink-disabled" aria-hidden="true" />
                    <span className="max-w-[180px] truncate font-medium text-ink">
                        {workspace.title}
                    </span>
                    <span className="ml-1.5">
                        <FormStatusBadge status={workspace.runtimeStatus} />
                    </span>
                </nav>

                <nav
                    aria-label="Form workspace tabs"
                    className="ml-2 flex h-[var(--topbar-height)] items-stretch gap-1"
                >
                    {tabs
                        .filter((t) => !t.hidden)
                        .map((tab) => {
                            const isActive = tab.key === activeTab;
                            return (
                                <Link
                                    key={tab.key}
                                    href={tab.href}
                                    aria-current={isActive ? 'page' : undefined}
                                    className={cn(
                                        'relative inline-flex items-center gap-1.5 whitespace-nowrap px-2.5 text-[13px] font-medium transition-colors',
                                        isActive
                                            ? 'text-ink'
                                            : 'text-ink-muted hover:text-ink-secondary',
                                    )}
                                >
                                    <span>{tab.label}</span>
                                    {typeof tab.count === 'number' && (
                                        <span className="rounded-sm bg-subtle px-1.5 py-0.5 text-[11px] font-medium leading-none text-ink-secondary tabular-nums">
                                            {tab.count}
                                        </span>
                                    )}
                                    {isActive && (
                                        <span
                                            className="pointer-events-none absolute right-2 bottom-0 left-2 h-[2px] rounded-t-full bg-signal"
                                            aria-hidden="true"
                                        />
                                    )}
                                </Link>
                            );
                        })}
                </nav>
            </div>

            <div className="hidden shrink-0 items-center gap-2 lg:flex">
                <button
                    type="button"
                    onClick={helpers.openCommandPalette}
                    aria-label="Open command palette"
                    className="inline-flex h-8 items-center gap-1.5 rounded-md border border-border bg-subtle px-2 text-xs text-ink-muted transition-colors hover:border-border-strong hover:text-ink"
                >
                    <Search className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />
                    <Kbd>⌘K</Kbd>
                </button>

                {workspace.previewPath && (
                    <a
                        href={workspace.previewPath}
                        target="_blank"
                        rel="noopener noreferrer"
                        className="inline-flex h-8 items-center gap-1.5 whitespace-nowrap rounded-md border border-transparent px-2.5 text-[12.5px] font-medium text-ink-secondary transition-colors hover:bg-interactive-hover hover:text-ink"
                    >
                        <span>Preview</span>
                        <span className="font-mono text-[12px] text-ink-muted">
                            {workspace.previewPath}
                        </span>
                        <ExternalLink className="h-3 w-3 text-ink-muted" aria-hidden="true" />
                    </a>
                )}

                {onSave && workspace.canManage && (
                    <Button
                        type="button"
                        size="sm"
                        onClick={onSave}
                        disabled={saving}
                        className="h-8 gap-2 px-3"
                    >
                        {saving ? (
                            <Loader2 className="h-3.5 w-3.5 animate-spin" aria-hidden="true" />
                        ) : dirty ? (
                            <span
                                className="h-1.5 w-1.5 rounded-full bg-signal"
                                aria-hidden="true"
                            />
                        ) : null}
                        <span>{saveLabel}</span>
                        <kbd className="rounded bg-white/15 px-1 py-0.5 font-mono text-[10px] leading-none text-current/80 dark:bg-black/15">
                            ⌘S
                        </kbd>
                    </Button>
                )}

                {/* Tabs and actions already fill this bar below `xl`. */}
                <div className="hidden xl:flex">{helpers.viewSiteLink}</div>
                {helpers.userMenu}
            </div>
        </header>
    );
}
