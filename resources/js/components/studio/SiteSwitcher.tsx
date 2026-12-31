/**
 * Multi-Site Switcher (`T5.8`).
 *
 * Matches Paraframe `frame:1wo4w6opw7` (top-bar pill `"FR · Fieldnotes FR"` with Globe icon and
 * chevron) and supports switching active CP sites via `POST /cp/sites/switch` (or navigating
 * directly to a linked entry localization when used inside `Entries/Edit.tsx`).
 */

import { router } from '@inertiajs/react';
import { Check, ChevronDown, Globe2 } from 'lucide-react';
import {
    DropdownMenu,
    DropdownMenuContent,
    DropdownMenuItem,
    DropdownMenuLabel,
    DropdownMenuSeparator,
    DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import { cn } from '@/lib/utils';
import type { EntryLocale } from '@/types/blueprint';
import type { SharedSite } from '@/types/inertia';

export interface SiteSwitcherProps {
    sites: readonly SharedSite[];
    activeSite: SharedSite;
    cpPrefix?: string;
    /** Optional entry-level locales when mounted inside `Entries/Edit.tsx`. */
    entryLocales?: readonly EntryLocale[];
    /** Optional override callback for site switching (e.g., to navigate to a localized entry or localize). */
    onSelectSite?: (site: SharedSite, locale?: EntryLocale) => void;
    className?: string;
}

function siteCodeFor(site: SharedSite): string {
    const base = site.locale.split(/[-_]/)[0]?.trim() || site.handle;
    return base.toUpperCase();
}

/**
 * Compact top-bar Site Switcher pill (`frame:1wo4w6opw7`).
 */
export function SiteSwitcher({
    sites,
    activeSite,
    cpPrefix = '/cp',
    entryLocales,
    onSelectSite,
    className,
}: SiteSwitcherProps) {
    if (sites.length === 0) {
        return null;
    }

    const normalizedPrefix = cpPrefix.replace(/\/+$/, '');
    const currentLocale = entryLocales?.find((loc) => loc.isCurrent);
    const activeCode = currentLocale?.code ?? siteCodeFor(activeSite);
    const activeName = currentLocale?.name ?? activeSite.name;

    const handleChoose = (site: SharedSite) => {
        const matchedLocale = entryLocales?.find((loc) => loc.site === site.handle);
        if (onSelectSite) {
            onSelectSite(site, matchedLocale);
            return;
        }
        if (matchedLocale?.editUrl && !matchedLocale.isCurrent) {
            router.visit(matchedLocale.editUrl, { preserveScroll: true });
            return;
        }
        if (site.handle === activeSite.handle) {
            return;
        }
        router.post(
            `${normalizedPrefix}/sites/switch`,
            { site: site.handle },
            { preserveScroll: true, preserveState: false },
        );
    };

    return (
        <DropdownMenu>
            <DropdownMenuTrigger asChild>
                <button
                    type="button"
                    data-testid="topbar-site-switcher"
                    aria-label={`Switch site: ${activeCode} · ${activeName}`}
                    className={cn(
                        'inline-flex h-8 shrink-0 items-center gap-1.5 rounded-md border border-border bg-subtle/60 px-2.5 text-xs transition-colors hover:border-border-strong hover:bg-subtle cursor-pointer',
                        className,
                    )}
                >
                    <Globe2
                        className="h-3.5 w-3.5 shrink-0 text-ink-muted"
                        strokeWidth={1.75}
                        aria-hidden="true"
                    />
                    <span className="font-mono text-[11px] font-semibold text-ink">
                        {activeCode}
                    </span>
                    <span className="text-ink-disabled" aria-hidden="true">
                        ·
                    </span>
                    <span className="max-w-[140px] truncate font-medium text-ink">
                        {activeName}
                    </span>
                    <ChevronDown
                        className="h-3.5 w-3.5 shrink-0 text-ink-muted"
                        strokeWidth={1.75}
                        aria-hidden="true"
                    />
                </button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="start" className="w-[248px]">
                <DropdownMenuLabel>Sites</DropdownMenuLabel>
                <DropdownMenuSeparator />
                {sites.map((site) => {
                    const loc = entryLocales?.find((item) => item.site === site.handle);
                    const isCurrent = loc ? loc.isCurrent : site.handle === activeSite.handle;
                    const code = loc?.code ?? siteCodeFor(site);

                    return (
                        <DropdownMenuItem
                            key={site.handle}
                            data-testid={`site-switcher-option-${site.handle}`}
                            onSelect={() => handleChoose(site)}
                            className="flex items-center justify-between gap-2.5"
                        >
                            <div className="flex min-w-0 items-center gap-2">
                                <span className="grid h-5 min-w-[26px] shrink-0 place-items-center rounded-sm border border-border bg-subtle px-1 font-mono text-[10px] font-semibold text-ink-secondary">
                                    {code}
                                </span>
                                <div className="min-w-0">
                                    <div className="truncate text-[13px] font-medium text-ink">
                                        {site.name}
                                    </div>
                                    <div className="truncate font-mono text-[11px] text-ink-muted">
                                        {site.urlPrefix === '/' ? site.domain : `${site.domain}${site.urlPrefix}`}
                                    </div>
                                </div>
                            </div>

                            <div className="flex shrink-0 items-center gap-1.5">
                                {loc && (
                                    <span
                                        className={cn(
                                            'rounded-sm px-1.5 py-0.5 text-[10.5px] font-medium',
                                            loc.outdatedCount && loc.outdatedCount > 0
                                                ? 'bg-warning-soft text-draft'
                                                : loc.entryId
                                                  ? 'bg-subtle text-ink-secondary'
                                                  : 'text-ink-muted',
                                        )}
                                    >
                                        {loc.outdatedCount && loc.outdatedCount > 0
                                            ? `${loc.outdatedCount} outdated`
                                            : loc.entryId
                                              ? loc.isOrigin
                                                  ? 'Origin'
                                                  : 'Translated'
                                              : 'Missing'}
                                    </span>
                                )}
                                {isCurrent && (
                                    <Check
                                        className="h-3.5 w-3.5 shrink-0 text-signal-strong"
                                        strokeWidth={2}
                                        aria-hidden="true"
                                    />
                                )}
                            </div>
                        </DropdownMenuItem>
                    );
                })}
            </DropdownMenuContent>
        </DropdownMenu>
    );
}
