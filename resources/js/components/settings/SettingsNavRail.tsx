import * as React from 'react';
import { Link } from '@inertiajs/react';
import {
    GitBranch,
    Globe2,
    Image as ImageIcon,
    KeyRound,
    Palette,
    Users,
    Webhook,
    Wrench,
} from 'lucide-react';
import { AiIcon } from '@/components/icons/AiIcon';
import { cn } from '@/lib/utils';

export type SettingsNavKey =
    | 'general'
    | 'sites'
    | 'users'
    | 'presets'
    | 'ai'
    | 'mcp'
    | 'webhooks'
    | 'git'
    | 'maintenance';

export type SettingsIndexTabKey = Exclude<SettingsNavKey, 'ai' | 'mcp' | 'git'>;

export const SETTINGS_NAV_GROUPS: ReadonlyArray<{
    label: string;
    items: ReadonlyArray<{
        key: SettingsNavKey;
        label: string;
        icon: React.ComponentType<{ className?: string; strokeWidth?: number }>;
    }>;
}> = [
    {
        label: 'Studio',
        items: [
            { key: 'general', label: 'General', icon: Palette },
            { key: 'sites', label: 'Sites', icon: Globe2 },
            { key: 'users', label: 'Users & roles', icon: Users },
            { key: 'presets', label: 'Image presets', icon: ImageIcon },
        ],
    },
    {
        label: 'Developers',
        items: [
            { key: 'ai', label: 'AI', icon: AiIcon },
            { key: 'mcp', label: 'MCP tokens', icon: KeyRound },
            { key: 'webhooks', label: 'Webhooks', icon: Webhook },
            { key: 'git', label: 'Git', icon: GitBranch },
        ],
    },
    {
        label: 'System',
        items: [{ key: 'maintenance', label: 'Maintenance', icon: Wrench }],
    },
];

export interface SettingsNavRailProps {
    activeKey: SettingsNavKey;
    settingsUrl: string;
    aiSettingsUrl: string;
    tokensUrl: string;
    gitSettingsUrl?: string;
    /** When provided (on `Settings/Index`), Studio/Webhooks/System items switch tabs in-place. */
    onSelectIndexTab?: (tab: SettingsIndexTabKey) => void;
}

function hrefForItem(
    key: SettingsNavKey,
    settingsUrl: string,
    aiSettingsUrl: string,
    tokensUrl: string,
    gitSettingsUrl?: string,
): string {
    if (key === 'ai') return aiSettingsUrl;
    if (key === 'mcp') return tokensUrl;
    if (key === 'git') {
        return gitSettingsUrl || `${settingsUrl.replace(/\/+$/, '')}/git`;
    }
    return `${settingsUrl}?tab=${key}`;
}

/**
 * Shared Settings secondary navigation (desktop left rail) eliminating duplication across
 * `Settings/Index`, `Settings/Ai`, `Settings/Tokens`, and `Settings/Git`.
 */
export function SettingsDesktopNavRail({
    activeKey,
    settingsUrl,
    aiSettingsUrl,
    tokensUrl,
    gitSettingsUrl,
    onSelectIndexTab,
}: SettingsNavRailProps) {
    return (
        <aside
            aria-label="Settings navigation"
            className="hidden w-[228px] shrink-0 flex-col gap-5 overflow-y-auto border-r border-border bg-canvas/50 p-4 md:flex"
        >
            {SETTINGS_NAV_GROUPS.map((group) => (
                <div key={group.label} className="space-y-1">
                    <div className="px-2.5 text-[10.5px] font-semibold uppercase tracking-[0.06em] text-ink-muted">
                        {group.label}
                    </div>
                    <div className="space-y-0.5">
                        {group.items.map((item) => {
                            const Icon = item.icon;
                            const active = activeKey === item.key;
                            const isInPageTab =
                                Boolean(onSelectIndexTab) &&
                                item.key !== 'ai' &&
                                item.key !== 'mcp' &&
                                item.key !== 'git';

                            const className = cn(
                                'flex w-full items-center gap-2.5 rounded-sm px-2.5 py-1.5 text-left text-[13px] transition-colors cursor-pointer',
                                active
                                    ? 'bg-subtle font-medium text-ink'
                                    : 'text-ink-secondary hover:bg-subtle hover:text-ink',
                            );
                            const iconClassName = cn(
                                'h-3.5 w-3.5 shrink-0',
                                active ? 'text-signal-strong' : 'text-ink-muted',
                            );

                            if (isInPageTab && onSelectIndexTab) {
                                return (
                                    <button
                                        key={item.key}
                                        type="button"
                                        onClick={() =>
                                            onSelectIndexTab(item.key as SettingsIndexTabKey)
                                        }
                                        aria-current={active ? 'page' : undefined}
                                        className={className}
                                    >
                                        <Icon className={iconClassName} strokeWidth={1.75} />
                                        <span className="truncate">{item.label}</span>
                                    </button>
                                );
                            }

                            if (active && !onSelectIndexTab) {
                                return (
                                    <span
                                        key={item.key}
                                        aria-current="page"
                                        className={cn(className, 'cursor-default')}
                                    >
                                        <Icon className={iconClassName} strokeWidth={1.75} />
                                        <span className="truncate">{item.label}</span>
                                    </span>
                                );
                            }

                            return (
                                <Link
                                    key={item.key}
                                    href={hrefForItem(
                                        item.key,
                                        settingsUrl,
                                        aiSettingsUrl,
                                        tokensUrl,
                                        gitSettingsUrl,
                                    )}
                                    className={className}
                                >
                                    <Icon className={iconClassName} strokeWidth={1.75} />
                                    <span className="truncate">{item.label}</span>
                                </Link>
                            );
                        })}
                    </div>
                </div>
            ))}
        </aside>
    );
}

/**
 * Shared Settings mobile horizontal switcher with consistent `aria-current="page"`.
 */
export function SettingsMobileNavBar({
    activeKey,
    settingsUrl,
    aiSettingsUrl,
    tokensUrl,
    gitSettingsUrl,
    onSelectIndexTab,
}: SettingsNavRailProps) {
    return (
        <nav aria-label="Settings sections" className="flex flex-wrap gap-1.5 md:hidden">
            {SETTINGS_NAV_GROUPS.flatMap((g) => g.items).map((item) => {
                const active = activeKey === item.key;
                const isInPageTab =
                    Boolean(onSelectIndexTab) &&
                    item.key !== 'ai' &&
                    item.key !== 'mcp' &&
                    item.key !== 'git';
                const className = cn(
                    'rounded-sm border px-2.5 py-1 text-[12px] font-medium transition-colors',
                    active
                        ? 'border-border-accent-soft bg-accent-soft text-ink'
                        : 'border-border bg-surface text-ink-secondary hover:bg-subtle',
                );

                if (isInPageTab && onSelectIndexTab) {
                    return (
                        <button
                            key={item.key}
                            type="button"
                            onClick={() => onSelectIndexTab(item.key as SettingsIndexTabKey)}
                            aria-current={active ? 'page' : undefined}
                            className={cn(className, 'cursor-pointer')}
                        >
                            {item.label}
                        </button>
                    );
                }

                if (active && !onSelectIndexTab) {
                    return (
                        <span key={item.key} aria-current="page" className={className}>
                            {item.label}
                        </span>
                    );
                }

                return (
                    <Link
                        key={item.key}
                        href={hrefForItem(
                            item.key,
                            settingsUrl,
                            aiSettingsUrl,
                            tokensUrl,
                            gitSettingsUrl,
                        )}
                        className={className}
                    >
                        {item.label}
                    </Link>
                );
            })}
        </nav>
    );
}
