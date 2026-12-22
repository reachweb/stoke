import * as React from 'react';
import { Link, router, usePage } from '@inertiajs/react';
import {
    Check,
    ChevronDown,
    ChevronRight,
    ChevronsUpDown,
    GitBranch,
    Globe2,
    Image as ImageIcon,
    Layers,
    LayoutTemplate,
    ListTree,
    Lock,
    LogOut,
    Menu,
    Monitor,
    Moon,
    PanelLeftClose,
    PanelLeftOpen,
    Search,
    Settings,
    Sparkles,
    Sun,
    Tags,
    X,
} from 'lucide-react';
import { CommandPalette } from '@/components/studio/CommandPalette';
import { StokeLogo, shouldUseStokeLogo } from '@/components/studio/StokeLogo';
import {
    DropdownMenu,
    DropdownMenuContent,
    DropdownMenuItem,
    DropdownMenuLabel,
    DropdownMenuSeparator,
    DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import { Kbd } from '@/components/ui/kbd';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import { Sheet, SheetContent, SheetDescription, SheetTitle } from '@/components/ui/sheet';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { useFlashToasts } from '@/hooks/useFlashToasts';
import { useHotkeys } from '@/hooks/useHotkeys';
import { useTheme, type ThemePreference } from '@/hooks/useTheme';
import { cn } from '@/lib/utils';
import type { SharedPageProps, SharedSite, SharedUser } from '@/types/inertia';

export type StudioNavSection =
    | 'home'
    | 'collections'
    | 'taxonomies'
    | 'navigations'
    | 'globals'
    | 'assets'
    | 'blueprints'
    | 'git'
    | 'ai-inbox'
    | 'settings';

export interface StudioBreadcrumb {
    label: string;
    href?: string;
}

export interface StudioTopBarHelpers {
    openCommandPalette: () => void;
    openMobileNav: () => void;
    userMenu: React.ReactNode;
}

export interface StudioLayoutProps {
    breadcrumbs?: StudioBreadcrumb[];
    activeSection?: StudioNavSection;
    /** Active collection handle when inside `/cp/collections/{handle}` so the Collections submenu highlights the child item (`frame:xc1wo8gc4i`). */
    activeCollectionHandle?: string;
    /** Explicit list of nav section keys to show locked/greyed (augmented automatically from `auth.user.permissions`). */
    lockedSections?: StudioNavSection[];
    topBarActions?: React.ReactNode;
    mobileAction?: React.ReactNode;
    /** Collapses the desktop left rail into a 56px (`w-14`) icon strip (`frame:8b0s8m1xx1`). */
    focusMode?: boolean;
    /** Forces the desktop left rail into its 56px icon strip (e.g., Split Live Preview `frame:x3jnuw562v`). */
    collapseRail?: boolean;
    /** Optional specialized top bar renderer (used by `Entries/Edit.tsx`). */
    customTopBar?: (helpers: StudioTopBarHelpers) => React.ReactNode;
    /** Disables outer `<main>` scrolling so split editors can manage independent scroll regions. */
    noMainScroll?: boolean;
    contentClassName?: string;
    children: React.ReactNode;
}

const RAIL_COLLAPSED_KEY = 'stoke-rail-collapsed';
const COLLECTIONS_SUBMENU_KEY = 'stoke-collections-submenu-open';

function hasPermission(
    user: SharedUser | null | undefined,
    required: string,
    scope?: string,
): boolean {
    if (!user) return false;
    if (user.isSuperAdmin) return true;
    const reqTrimmed = required.trim();
    if (!reqTrimmed) return false;
    const reqColon = reqTrimmed.indexOf(':');
    const reqAction = reqColon >= 0 ? reqTrimmed.slice(0, reqColon) : reqTrimmed;
    const reqScope = scope ?? (reqColon >= 0 ? reqTrimmed.slice(reqColon + 1) : undefined);

    const perms = user.permissions ?? [];
    for (const rawGranted of perms) {
        const granted = rawGranted.trim();
        if (!granted) continue;
        const colon = granted.indexOf(':');
        const grantedAction = colon >= 0 ? granted.slice(0, colon) : granted;
        const grantedScope = colon >= 0 ? granted.slice(colon + 1) : undefined;

        const actionMatch =
            grantedAction === '*' ||
            grantedAction === reqAction ||
            (grantedAction.endsWith('.*') && reqAction.startsWith(grantedAction.slice(0, -1)));
        if (!actionMatch) continue;

        // Mirror `User::permission_matches`: unscoped or wildcard scope matches any scope;
        // a scoped grant only matches the exact requested scope.
        if (grantedScope === undefined || grantedScope === '*' || grantedScope === reqScope) {
            return true;
        }
    }
    return false;
}

const THEME_OPTIONS: ReadonlyArray<{
    value: ThemePreference;
    label: string;
    icon: typeof Sun;
}> = [
    { value: 'light', label: 'Light', icon: Sun },
    { value: 'dark', label: 'Dark', icon: Moon },
    { value: 'system', label: 'System', icon: Monitor },
];

interface NavItemDef {
    key: StudioNavSection;
    label: string;
    href: string;
    icon: typeof Layers;
    count?: number;
    ahead?: number;
    aiCount?: number;
    locked?: boolean;
    lockedTitle?: string;
}

/**
 * Primary Stoke Control Panel shell (`T4.2`) implementing Paraframe `frame:tviegys4kj` (1440×900)
 * and `frame:ivpbjb3yda` (mobile navigation drawer, 390×844):
 * - Collapsible 248px (`--sidebar-width`) left Studio Rail with brand, site switcher, Content & System groups, and sync footer
 * - 52px (`--topbar-height`) sticky top bar with breadcrumbs, `Cmd+K` Command Palette pill, and avatar dropdown hosting Light/Dark/System theme toggle + Sign out
 * - Responsive `<1024px` (`lg`) slide-in navigation drawer with bottom user & theme switcher
 * - Global `CommandPalette` (`z-[130]`) and `useHotkeys` (`Cmd+K`, `G then C/H/I`)
 */
export function StudioLayout({
    breadcrumbs = [{ label: 'Home' }],
    activeSection,
    activeCollectionHandle,
    lockedSections = [],
    topBarActions,
    mobileAction,
    focusMode = false,
    collapseRail = false,
    customTopBar,
    noMainScroll = false,
    contentClassName,
    children,
}: StudioLayoutProps) {
    const page = usePage<SharedPageProps>();
    const brand = page.props.brand ?? {
        name: 'Stoke',
        accentHex: '',
        cpPrefix: '/cp',
        version: '0.2.1',
    };
    const cpPrefix = brand.cpPrefix || '/cp';
    const user = page.props.auth?.user ?? null;
    const nav = page.props.nav ?? {
        collections: [],
        taxonomies: [],
        globals: [],
        navigationsCount: 0,
        assetsCount: 0,
        git: { enabled: false, branch: 'main', ahead: 0, syncedLabel: 'synced' },
    };
    const sites: SharedSite[] = page.props.sites ?? [];
    const activeSite: SharedSite = page.props.activeSite ??
        sites[0] ?? {
            handle: 'default',
            name: brand.name,
            locale: 'en',
            urlPrefix: '/',
            domain: 'localhost',
            monogram: brand.name.slice(0, 2).toUpperCase() || 'ST',
            isDefault: true,
        };
    const aiPendingCount = page.props.aiPendingCount ?? 0;

    const { theme, setTheme } = useTheme();
    const [paletteOpen, setPaletteOpen] = React.useState(false);
    const [mobileDrawerOpen, setMobileDrawerOpen] = React.useState(false);
    const [collectionsFlyoutOpen, setCollectionsFlyoutOpen] = React.useState(false);
    const [collectionsExpanded, setCollectionsExpanded] = React.useState<boolean>(() => {
        if (activeSection === 'collections') return true;
        if (typeof window === 'undefined') return false;
        try {
            return window.localStorage.getItem(COLLECTIONS_SUBMENU_KEY) === 'true';
        } catch {
            return false;
        }
    });
    const [railCollapsed, setRailCollapsed] = React.useState<boolean>(() => {
        if (typeof window === 'undefined') return false;
        try {
            return window.localStorage.getItem(RAIL_COLLAPSED_KEY) === 'true';
        } catch {
            return false;
        }
    });

    React.useEffect(() => {
        if (activeSection === 'collections' && activeCollectionHandle) {
            setCollectionsExpanded(true);
        }
    }, [activeSection, activeCollectionHandle]);

    const toggleCollectionsExpanded = React.useCallback(() => {
        setCollectionsExpanded((prev) => {
            const next = !prev;
            try {
                window.localStorage.setItem(COLLECTIONS_SUBMENU_KEY, String(next));
            } catch {
                // Ignore storage errors.
            }
            return next;
        });
    }, []);

    const toggleRailCollapsed = React.useCallback(() => {
        setRailCollapsed((prev) => {
            const next = !prev;
            try {
                window.localStorage.setItem(RAIL_COLLAPSED_KEY, String(next));
            } catch {
                // Ignore storage errors.
            }
            return next;
        });
    }, []);

    // Bridge both Inertia v3 top-level `page.flash` (`inertia.flash(...)`) and session-shared
    // `page.props.flash` into Sonner toasts once per unique payload.
    useFlashToasts(page.flash, page.props.flash);

    const collectionsIndexUrl = `${cpPrefix}/collections`;

    useHotkeys({
        onOpenCommandPalette: () => setPaletteOpen((open) => !open),
        onGoToHome: () => router.visit(cpPrefix),
        onGoToCollections: () => router.visit(collectionsIndexUrl),
        onGoToInbox: () => router.visit(`${cpPrefix}/ai-inbox`),
    });

    const isLocked = React.useCallback(
        (key: StudioNavSection, requiredPerm?: string): boolean => {
            if (lockedSections.includes(key)) return true;
            if (!requiredPerm || !user) return false;
            return !hasPermission(user, requiredPerm);
        },
        [lockedSections, user],
    );

    const contentItems: NavItemDef[] = React.useMemo(
        () => [
            {
                key: 'collections',
                label: 'Collections',
                href: collectionsIndexUrl,
                icon: Layers,
                count: nav.collections.length,
            },
            {
                key: 'taxonomies',
                label: 'Taxonomies',
                href:
                    nav.taxonomies.length > 0
                        ? `${cpPrefix}/taxonomies/${nav.taxonomies[0].handle}`
                        : `${cpPrefix}/taxonomies`,
                icon: Tags,
                count: nav.taxonomies.length,
            },
            {
                key: 'navigations',
                label: 'Navigations',
                href: `${cpPrefix}/navigations`,
                icon: ListTree,
                count: nav.navigationsCount,
            },
            {
                key: 'globals',
                label: 'Globals',
                href:
                    nav.globals.length > 0
                        ? `${cpPrefix}/globals/${nav.globals[0].handle}`
                        : `${cpPrefix}/globals`,
                icon: Globe2,
                count: nav.globals.length,
            },
            {
                key: 'assets',
                label: 'Assets',
                href: `${cpPrefix}/assets`,
                icon: ImageIcon,
                count: nav.assetsCount,
            },
        ],
        [collectionsIndexUrl, cpPrefix, nav],
    );

    const systemItems: NavItemDef[] = React.useMemo(
        () => [
            {
                key: 'blueprints',
                label: 'Blueprints',
                href: `${cpPrefix}/blueprints`,
                icon: LayoutTemplate,
                locked: isLocked('blueprints', 'blueprints.manage'),
                lockedTitle: 'Requires the blueprints.manage permission',
            },
            {
                key: 'git',
                label: 'Git',
                href: `${cpPrefix}/git`,
                icon: GitBranch,
                ahead: nav.git.ahead,
            },
            {
                key: 'ai-inbox',
                label: 'AI / MCP Inbox',
                href: `${cpPrefix}/ai-inbox`,
                icon: Sparkles,
                aiCount: aiPendingCount,
            },
            {
                key: 'settings',
                label: 'Settings',
                href: `${cpPrefix}/settings`,
                icon: Settings,
                locked: isLocked('settings', 'settings.manage'),
                lockedTitle: 'Requires the settings.manage permission',
            },
        ],
        [aiPendingCount, cpPrefix, isLocked, nav.git.ahead],
    );

    const brandInitial = brand.name.trim().charAt(0).toUpperCase() || 'S';
    const useStokeLogo = shouldUseStokeLogo(brand);
    const version = brand.version ?? '0.2.1';
    const currentTitle = breadcrumbs[breadcrumbs.length - 1]?.label ?? 'Home';

    const handleSwitchSite = (site: SharedSite): void => {
        if (site.handle === activeSite.handle) return;
        router.post(
            `${cpPrefix}/sites/switch`,
            { site: site.handle },
            { preserveScroll: true, preserveState: false },
        );
    };

    const handleSignOut = (): void => {
        router.post(`${cpPrefix}/logout`);
    };

    const effectiveRailCollapsed = focusMode || collapseRail || railCollapsed;

    const renderNavList = (mobile: boolean) => {
        const collapsed = !mobile && effectiveRailCollapsed;
        const itemHeight = mobile ? 'h-[42px] text-[15px] gap-3 px-3 rounded-md' : 'h-8 text-[13.5px] gap-2.5 px-2.5 rounded-sm';
        const iconSize = mobile ? 'h-[18px] w-[18px]' : 'h-4 w-4';

        const renderGroup = (heading: string, items: NavItemDef[]) => (
            <div>
                {!collapsed && (
                    <div
                        className={cn(
                            'text-[11px] font-medium uppercase tracking-[0.6px] text-ink-muted',
                            mobile ? 'px-3 pb-1.5 pt-4' : 'px-2.5 pb-1.5 pt-3.5',
                        )}
                    >
                        {heading}
                    </div>
                )}
                <ul className="space-y-0.5">
                    {items.map((item) => {
                        const Icon = item.icon;
                        const active = activeSection === item.key;

                        // Collections expandable submenu & collapsed flyout (`frame:zt9mxoc1nm`,
                        // `frame:xc1wo8gc4i`, `frame:eig8ud8d67`, `frame:vcjv9fcp6i`).
                        // When `nav.collections` is empty (`frame:08wwm4pca2`), fall through to the
                        // standard plain row with count `0` and no disclosure chevron.
                        if (
                            item.key === 'collections' &&
                            !item.locked &&
                            nav.collections.length > 0
                        ) {
                            const hasActiveChild =
                                active &&
                                Boolean(activeCollectionHandle) &&
                                nav.collections.some((c) => c.handle === activeCollectionHandle);
                            const parentActive = active && !hasActiveChild;

                            // Collapsed 56px desktop rail: Popover flyout replacing tooltip (`frame:eig8ud8d67`).
                            if (collapsed) {
                                return (
                                    <li key={item.key}>
                                        <Popover
                                            open={collectionsFlyoutOpen}
                                            onOpenChange={setCollectionsFlyoutOpen}
                                        >
                                            <PopoverTrigger asChild>
                                                <button
                                                    type="button"
                                                    aria-label="Collections"
                                                    aria-expanded={collectionsFlyoutOpen}
                                                    className={cn(
                                                        'relative flex h-8 w-full items-center justify-center rounded-sm transition-colors cursor-pointer focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-border-focus',
                                                        active
                                                            ? 'bg-accent-soft text-ink font-semibold'
                                                            : 'text-ink-secondary hover:bg-interactive-hover hover:text-ink',
                                                    )}
                                                >
                                                    {active && (
                                                        <span
                                                            className="pointer-events-none absolute -left-2 top-1.5 bottom-1.5 w-[3px] rounded-r-[3px] bg-signal"
                                                            aria-hidden="true"
                                                        />
                                                    )}
                                                    <Icon
                                                        className={cn(
                                                            'h-4 w-4 shrink-0',
                                                            active
                                                                ? 'text-signal-strong'
                                                                : 'text-ink-muted',
                                                        )}
                                                        strokeWidth={1.75}
                                                        aria-hidden="true"
                                                    />
                                                </button>
                                            </PopoverTrigger>
                                            <PopoverContent
                                                side="right"
                                                align="start"
                                                sideOffset={10}
                                                className="w-[216px] rounded-md border border-border bg-elevated px-0 py-1.5 shadow-md"
                                            >
                                                <div className="px-1.5">
                                                    <Link
                                                        href={collectionsIndexUrl}
                                                        onClick={() =>
                                                            setCollectionsFlyoutOpen(false)
                                                        }
                                                        aria-current={
                                                            parentActive ? 'page' : undefined
                                                        }
                                                        className={cn(
                                                            'relative flex h-8 items-center rounded-sm px-2.5 text-[13px] font-medium transition-colors',
                                                            parentActive
                                                                ? 'bg-accent-soft font-semibold text-ink'
                                                                : 'text-ink hover:bg-interactive-hover',
                                                        )}
                                                    >
                                                        {parentActive && (
                                                            <span
                                                                className="pointer-events-none absolute -left-1.5 top-1.5 bottom-1.5 w-[3px] rounded-r-[3px] bg-signal"
                                                                aria-hidden="true"
                                                            />
                                                        )}
                                                        <span className="truncate">
                                                            All collections
                                                        </span>
                                                        <span className="ml-auto text-xs text-ink-muted tabular-nums">
                                                            {nav.collections.length}
                                                        </span>
                                                    </Link>
                                                </div>
                                                <div
                                                    className="my-1.5 border-t border-border"
                                                    role="separator"
                                                />
                                                <ul className="max-h-[320px] space-y-0.5 overflow-y-auto px-1.5">
                                                    {nav.collections.map((col) => {
                                                        const childActive =
                                                            active &&
                                                            activeCollectionHandle === col.handle;
                                                        return (
                                                            <li key={col.handle}>
                                                                <Link
                                                                    href={`${cpPrefix}/collections/${col.handle}`}
                                                                    onClick={() =>
                                                                        setCollectionsFlyoutOpen(
                                                                            false,
                                                                        )
                                                                    }
                                                                    aria-current={
                                                                        childActive
                                                                            ? 'page'
                                                                            : undefined
                                                                    }
                                                                    className={cn(
                                                                        'relative flex h-8 items-center rounded-sm px-2.5 text-[13px] transition-colors',
                                                                        childActive
                                                                            ? 'bg-accent-soft font-semibold text-ink'
                                                                            : 'text-ink-secondary hover:bg-interactive-hover hover:text-ink',
                                                                    )}
                                                                >
                                                                    {childActive && (
                                                                        <span
                                                                            className="pointer-events-none absolute -left-1.5 top-1.5 bottom-1.5 w-[3px] rounded-r-[3px] bg-signal"
                                                                            aria-hidden="true"
                                                                        />
                                                                    )}
                                                                    <span className="truncate">
                                                                        {col.title}
                                                                    </span>
                                                                    <span className="ml-auto text-xs text-ink-muted tabular-nums">
                                                                        {col.entryCount}
                                                                    </span>
                                                                </Link>
                                                            </li>
                                                        );
                                                    })}
                                                </ul>
                                            </PopoverContent>
                                        </Popover>
                                    </li>
                                );
                            }

                            const submenuId = mobile
                                ? 'mobile-nav-collections-sub'
                                : 'nav-collections-sub';
                            const DisclosureIcon = collectionsExpanded ? ChevronDown : ChevronRight;
                            // In the expanded mobile drawer, the child "All collections" row owns
                            // the active coral highlight and `aria-current="page"` so the drawer
                            // never displays two simultaneous active rows.
                            const parentRowActive =
                                parentActive && (!mobile || !collectionsExpanded);

                            return (
                                <li key={item.key}>
                                    <div
                                        id={mobile ? undefined : 'nav-collections'}
                                        className={cn(
                                            'relative flex items-center transition-colors',
                                            mobile ? 'h-11 rounded-md pr-1' : 'h-8 rounded-sm pr-1.5',
                                            parentRowActive
                                                ? 'bg-accent-soft font-semibold text-ink'
                                                : 'font-medium text-ink-secondary hover:bg-interactive-hover hover:text-ink',
                                        )}
                                    >
                                        {parentRowActive && (
                                            <span
                                                className="pointer-events-none absolute -left-3 top-1.5 bottom-1.5 w-[3px] rounded-r-[3px] bg-signal"
                                                aria-hidden="true"
                                            />
                                        )}
                                        <Link
                                            href={collectionsIndexUrl}
                                            onClick={() => {
                                                if (mobile) setMobileDrawerOpen(false);
                                            }}
                                            aria-current={parentRowActive ? 'page' : undefined}
                                            className={cn(
                                                'flex h-full min-w-0 flex-1 items-center rounded-sm focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-border-focus',
                                                mobile
                                                    ? 'gap-3 pl-3 pr-2 text-[15px]'
                                                    : 'gap-2.5 pl-2.5 pr-1.5 text-[13.5px]',
                                            )}
                                        >
                                            <Icon
                                                className={cn(
                                                    'shrink-0',
                                                    iconSize,
                                                    parentRowActive
                                                        ? 'text-signal-strong'
                                                        : 'text-ink-muted',
                                                )}
                                                strokeWidth={1.75}
                                                aria-hidden="true"
                                            />
                                            <span className="truncate">{item.label}</span>
                                            <span
                                                className={cn(
                                                    'ml-auto text-ink-muted tabular-nums',
                                                    mobile ? 'text-[13px]' : 'text-xs',
                                                )}
                                            >
                                                {nav.collections.length}
                                            </span>
                                        </Link>
                                        {mobile && (
                                            <span
                                                className="h-5 w-px shrink-0 bg-border"
                                                aria-hidden="true"
                                            />
                                        )}
                                        <button
                                            type="button"
                                            onClick={toggleCollectionsExpanded}
                                            aria-expanded={collectionsExpanded}
                                            aria-controls={submenuId}
                                            aria-label={
                                                collectionsExpanded
                                                    ? 'Collapse Collections'
                                                    : 'Expand Collections'
                                            }
                                            className={cn(
                                                'grid shrink-0 place-items-center text-ink-secondary transition-colors cursor-pointer focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-border-focus',
                                                mobile
                                                    ? 'h-10 w-10 rounded-md hover:bg-subtle hover:text-ink'
                                                    : 'h-5 w-5 rounded-[5px] bg-ink/[0.06] hover:bg-ink/[0.12] hover:text-ink',
                                            )}
                                        >
                                            <DisclosureIcon
                                                className={mobile ? 'h-4 w-4' : 'h-3.5 w-3.5'}
                                                strokeWidth={1.75}
                                                aria-hidden="true"
                                            />
                                        </button>
                                    </div>

                                    {collectionsExpanded && (
                                        <ul
                                            id={submenuId}
                                            className={cn(
                                                'border-l border-border space-y-0.5',
                                                mobile
                                                    ? 'ml-5 mt-1 mb-1.5 pl-2.5'
                                                    : 'ml-[17px] mt-1 mb-1.5 pl-2',
                                            )}
                                        >
                                            {mobile && (
                                                <li>
                                                    <Link
                                                        href={collectionsIndexUrl}
                                                        onClick={() => setMobileDrawerOpen(false)}
                                                        aria-current={
                                                            parentActive ? 'page' : undefined
                                                        }
                                                        className={cn(
                                                            'relative flex h-11 items-center rounded-md px-3 text-[14.5px] transition-colors',
                                                            parentActive
                                                                ? 'bg-accent-soft font-semibold text-ink'
                                                                : 'text-ink-secondary hover:bg-interactive-hover hover:text-ink',
                                                        )}
                                                    >
                                                        {parentActive && (
                                                            <span
                                                                className="pointer-events-none absolute -left-[11px] top-2 bottom-2 w-[3px] rounded-r-[3px] bg-signal"
                                                                aria-hidden="true"
                                                            />
                                                        )}
                                                        <span className="truncate">
                                                            All collections
                                                        </span>
                                                    </Link>
                                                </li>
                                            )}
                                            {nav.collections.map((col) => {
                                                const childActive =
                                                    active &&
                                                    activeCollectionHandle === col.handle;
                                                return (
                                                    <li key={col.handle}>
                                                        <Link
                                                            href={`${cpPrefix}/collections/${col.handle}`}
                                                            onClick={() => {
                                                                if (mobile)
                                                                    setMobileDrawerOpen(false);
                                                            }}
                                                            aria-current={
                                                                childActive ? 'page' : undefined
                                                            }
                                                            className={cn(
                                                                'relative flex items-center transition-colors focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-border-focus',
                                                                mobile
                                                                    ? 'h-11 rounded-md px-3 text-[14.5px]'
                                                                    : 'h-7 rounded-sm px-2.5 text-[13px]',
                                                                childActive
                                                                    ? 'bg-accent-soft font-semibold text-ink'
                                                                    : 'text-ink-secondary hover:bg-interactive-hover hover:text-ink',
                                                            )}
                                                        >
                                                            {childActive && (
                                                                <span
                                                                    className={cn(
                                                                        'pointer-events-none absolute w-[3px] rounded-r-[3px] bg-signal',
                                                                        mobile
                                                                            ? '-left-[11px] top-2 bottom-2'
                                                                            : '-left-[9px] top-1 bottom-1',
                                                                    )}
                                                                    aria-hidden="true"
                                                                />
                                                            )}
                                                            <span className="truncate">
                                                                {col.title}
                                                            </span>
                                                            <span
                                                                className={cn(
                                                                    'ml-auto text-ink-muted tabular-nums',
                                                                    mobile
                                                                        ? 'text-[13px]'
                                                                        : 'text-xs',
                                                                )}
                                                            >
                                                                {col.entryCount}
                                                            </span>
                                                        </Link>
                                                    </li>
                                                );
                                            })}
                                        </ul>
                                    )}
                                </li>
                            );
                        }

                        const linkNode = (
                            <Link
                                href={item.href}
                                onClick={() => {
                                    if (mobile) setMobileDrawerOpen(false);
                                }}
                                title={item.locked ? item.lockedTitle : collapsed ? item.label : undefined}
                                aria-current={active ? 'page' : undefined}
                                className={cn(
                                    'relative flex items-center font-medium transition-colors',
                                    itemHeight,
                                    collapsed && 'justify-center px-0',
                                    item.locked
                                        ? 'text-ink-disabled hover:bg-subtle/50'
                                        : active
                                          ? 'bg-accent-soft text-ink font-medium'
                                          : 'text-ink-secondary hover:bg-interactive-hover hover:text-ink',
                                )}
                            >
                                {active && !item.locked && (
                                    <span
                                        className={cn(
                                            'pointer-events-none absolute top-1.5 bottom-1.5 w-[3px] rounded-r-[3px] bg-signal',
                                            collapsed ? '-left-2' : '-left-3',
                                        )}
                                        aria-hidden="true"
                                    />
                                )}
                                <Icon
                                    className={cn(
                                        'shrink-0',
                                        iconSize,
                                        item.locked
                                            ? 'text-ink-disabled'
                                            : active
                                              ? item.key === 'ai-inbox'
                                                  ? 'text-ai'
                                                  : 'text-signal-strong'
                                              : 'text-ink-muted',
                                    )}
                                    strokeWidth={1.75}
                                    aria-hidden="true"
                                />
                                {collapsed &&
                                    !item.locked &&
                                    typeof item.aiCount === 'number' &&
                                    item.aiCount > 0 && (
                                        <span className="absolute right-0.5 top-0.5 grid h-3.5 min-w-3.5 place-items-center rounded-full bg-ai px-0.5 text-[9px] font-semibold leading-none text-on-ai tabular-nums">
                                            {item.aiCount}
                                        </span>
                                    )}
                                {!collapsed && <span className="truncate">{item.label}</span>}

                                {!collapsed && item.locked && (
                                    <Lock
                                        className="ml-auto h-[13px] w-[13px] shrink-0 text-ink-disabled"
                                        strokeWidth={1.75}
                                        aria-label="Restricted"
                                    />
                                )}

                                {!collapsed && !item.locked && typeof item.count === 'number' && (
                                    <span
                                        className={cn(
                                            'ml-auto text-ink-muted tabular-nums',
                                            mobile ? 'text-[13px]' : 'text-xs',
                                        )}
                                    >
                                        {item.count}
                                    </span>
                                )}

                                {!collapsed &&
                                    !item.locked &&
                                    typeof item.ahead === 'number' &&
                                    item.ahead > 0 && (
                                        <span className="ml-auto rounded-sm border border-border bg-subtle px-1.5 font-mono text-[11px] leading-[18px] text-ink-secondary tabular-nums">
                                            {item.ahead} ahead
                                        </span>
                                    )}

                                {!collapsed &&
                                    !item.locked &&
                                    typeof item.aiCount === 'number' &&
                                    item.aiCount > 0 && (
                                        <span className="ml-auto grid h-[18px] min-w-[20px] place-items-center rounded-full bg-ai px-1.5 text-[11px] font-semibold text-on-ai tabular-nums">
                                            {item.aiCount}
                                        </span>
                                    )}
                            </Link>
                        );

                        return (
                            <li key={item.key}>
                                {collapsed ? (
                                    <Tooltip>
                                        <TooltipTrigger asChild>{linkNode}</TooltipTrigger>
                                        <TooltipContent side="right" className="flex items-center gap-2">
                                            <span>{item.label}</span>
                                            {typeof item.count === 'number' && (
                                                <span className="font-mono text-[11px] opacity-75 tabular-nums">
                                                    {item.count}
                                                </span>
                                            )}
                                        </TooltipContent>
                                    </Tooltip>
                                ) : (
                                    linkNode
                                )}
                            </li>
                        );
                    })}
                </ul>
            </div>
        );

        return (
            <nav
                aria-label="Primary studio navigation"
                className={cn('flex-1 overflow-y-auto py-2', collapsed ? 'px-2' : 'px-3')}
            >
                {renderGroup('Content', contentItems)}
                {collapsed && <div className="my-2.5 border-t border-border" />}
                {renderGroup('System', systemItems)}
            </nav>
        );
    };

    const renderSiteSwitcher = (mobile: boolean) => {
        const collapsed = !mobile && effectiveRailCollapsed;
        return (
            <div className={cn('mx-3 mt-3 mb-1', collapsed && 'mx-2')}>
                <DropdownMenu>
                    <DropdownMenuTrigger asChild>
                        <button
                            type="button"
                            aria-label={`Switch site: ${activeSite.name}`}
                            className={cn(
                                'flex w-full items-center gap-2.5 rounded-md border border-border bg-surface text-left shadow-sm transition-colors hover:bg-subtle cursor-pointer',
                                mobile ? 'h-12 px-3' : 'h-10 px-2.5',
                                collapsed && 'justify-center px-0',
                            )}
                        >
                            <span
                                className={cn(
                                    'grid shrink-0 place-items-center rounded-sm border border-border bg-subtle font-semibold tracking-[0.2px] text-ink-secondary',
                                    mobile ? 'h-[26px] w-[26px] text-[10px]' : 'h-[22px] w-[22px] text-[10px]',
                                )}
                                aria-hidden="true"
                            >
                                {activeSite.monogram}
                            </span>
                            {!collapsed && (
                                <>
                                    <div className="min-w-0 flex-1 leading-4">
                                        <span
                                            className={cn(
                                                'block truncate font-medium text-ink',
                                                mobile ? 'text-sm' : 'text-[13px]',
                                            )}
                                        >
                                            {activeSite.name}
                                        </span>
                                        <span className="block truncate font-mono text-[11px] text-ink-muted">
                                            {activeSite.domain}
                                        </span>
                                    </div>
                                    <ChevronsUpDown
                                        className={cn(
                                            'shrink-0 text-ink-muted',
                                            mobile ? 'h-4 w-4' : 'h-3.5 w-3.5',
                                        )}
                                        strokeWidth={1.75}
                                        aria-hidden="true"
                                    />
                                </>
                            )}
                        </button>
                    </DropdownMenuTrigger>
                    <DropdownMenuContent align="start" className="w-[224px]">
                        <DropdownMenuLabel>Sites</DropdownMenuLabel>
                        {sites.length > 0 ? (
                            sites.map((site) => (
                                <DropdownMenuItem
                                    key={site.handle}
                                    onSelect={() => handleSwitchSite(site)}
                                    className="flex items-center gap-2.5"
                                >
                                    <span className="grid h-5 w-5 shrink-0 place-items-center rounded-sm border border-border bg-subtle text-[10px] font-semibold text-ink-secondary">
                                        {site.monogram}
                                    </span>
                                    <div className="min-w-0 flex-1">
                                        <div className="truncate font-medium text-ink">
                                            {site.name}
                                        </div>
                                        <div className="truncate font-mono text-[11px] text-ink-muted">
                                            {site.domain}
                                        </div>
                                    </div>
                                    {site.handle === activeSite.handle && (
                                        <Check className="h-3.5 w-3.5 text-signal-strong" aria-hidden="true" />
                                    )}
                                </DropdownMenuItem>
                            ))
                        ) : (
                            <DropdownMenuItem disabled>{activeSite.name}</DropdownMenuItem>
                        )}
                    </DropdownMenuContent>
                </DropdownMenu>
            </div>
        );
    };

    return (
        <div className="flex h-screen overflow-hidden bg-canvas text-ink">
            {/* Desktop Left Studio Rail (248px default, 56px in Focus Mode / collapsed) */}
            <aside
                aria-label="Studio sidebar"
                data-rail-collapsed={effectiveRailCollapsed ? 'true' : 'false'}
                className={cn(
                    'hidden shrink-0 flex-col border-r border-border bg-surface transition-[width] duration-150 lg:flex',
                    effectiveRailCollapsed ? 'w-14' : 'w-[var(--sidebar-width)]',
                )}
            >
                <div
                    className={cn(
                        'flex h-[var(--topbar-height)] shrink-0 items-center border-b border-border',
                        effectiveRailCollapsed ? 'justify-center px-2' : 'gap-2.5 px-4',
                    )}
                >
                    <Link
                        href={cpPrefix}
                        aria-label={useStokeLogo ? 'Stoke' : effectiveRailCollapsed ? brand.name : undefined}
                        className="flex min-w-0 items-center gap-2.5 rounded-sm focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-border-focus"
                    >
                        {useStokeLogo ? (
                            effectiveRailCollapsed ? (
                                <StokeLogo variant="robin" decorative className="h-7 w-auto" />
                            ) : (
                                <>
                                    <StokeLogo variant="logo" decorative className="h-7 w-auto" />
                                    <span className="shrink-0 rounded-sm border border-border bg-subtle px-1.5 font-mono text-[11px] leading-4 text-ink-secondary">
                                        v{version}
                                    </span>
                                </>
                            )
                        ) : (
                            <>
                                <span
                                    className="grid h-7 w-7 shrink-0 place-items-center rounded-sm bg-accent text-xs font-semibold text-on-accent shadow-sm"
                                    aria-hidden="true"
                                >
                                    {brandInitial}
                                </span>
                                {!effectiveRailCollapsed && (
                                    <>
                                        <span className="truncate text-sm font-semibold tracking-[-0.2px] text-ink">
                                            {brand.name}
                                        </span>
                                        <span className="shrink-0 rounded-sm border border-border bg-subtle px-1.5 font-mono text-[11px] leading-4 text-ink-secondary">
                                            v{version}
                                        </span>
                                    </>
                                )}
                            </>
                        )}
                    </Link>

                    {!effectiveRailCollapsed && (
                        <button
                            type="button"
                            onClick={toggleRailCollapsed}
                            aria-label="Collapse sidebar"
                            className="ml-auto inline-flex h-7 w-7 items-center justify-center rounded-sm text-ink-muted transition-colors hover:bg-subtle hover:text-ink cursor-pointer"
                        >
                            <PanelLeftClose className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />
                        </button>
                    )}
                </div>

                {renderSiteSwitcher(false)}
                {renderNavList(false)}

                <div
                    className={cn(
                        'flex shrink-0 items-center border-t border-border text-xs text-ink-muted',
                        effectiveRailCollapsed ? 'justify-center py-3' : 'gap-2 px-[22px] py-3',
                    )}
                >
                    {effectiveRailCollapsed ? (
                        focusMode || collapseRail ? (
                            <Tooltip>
                                <TooltipTrigger asChild>
                                    <span className="inline-flex h-7 w-7 items-center justify-center">
                                        <span
                                            className="h-2 w-2 rounded-full bg-published"
                                            aria-label={`${nav.git.branch} · ${nav.git.syncedLabel}`}
                                        />
                                    </span>
                                </TooltipTrigger>
                                <TooltipContent side="right">
                                    {nav.git.branch} · {nav.git.syncedLabel}
                                </TooltipContent>
                            </Tooltip>
                        ) : (
                            <button
                                type="button"
                                onClick={toggleRailCollapsed}
                                aria-label="Expand sidebar"
                                className="inline-flex h-7 w-7 items-center justify-center rounded-sm text-ink-muted hover:bg-subtle hover:text-ink cursor-pointer"
                            >
                                <PanelLeftOpen className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />
                            </button>
                        )
                    ) : (
                        <>
                            <span
                                className="h-1.5 w-1.5 shrink-0 rounded-full bg-published"
                                aria-hidden="true"
                            />
                            <span className="truncate">
                                {nav.git.branch} · {nav.git.syncedLabel}
                            </span>
                        </>
                    )}
                </div>
            </aside>

            {/* Mobile Slide-In Navigation Drawer (<1024px, matching frame:ivpbjb3yda) */}
            <Sheet open={mobileDrawerOpen} onOpenChange={setMobileDrawerOpen}>
                <SheetContent side="left" hideCloseButton className="p-0 lg:hidden">
                    <SheetTitle className="sr-only">Navigation menu</SheetTitle>
                    <SheetDescription className="sr-only">
                        Navigate across content collections, system views, and appearance preferences.
                    </SheetDescription>

                    <div className="flex h-14 shrink-0 items-center gap-2.5 border-b border-border pl-4 pr-3">
                        <Link
                            href={cpPrefix}
                            aria-label={useStokeLogo ? 'Stoke' : undefined}
                            onClick={() => setMobileDrawerOpen(false)}
                            className="flex items-center gap-2.5"
                        >
                            {useStokeLogo ? (
                                <StokeLogo variant="logo" decorative className="h-7 w-auto" />
                            ) : (
                                <>
                                    <span
                                        className="grid h-7 w-7 place-items-center rounded-sm bg-accent text-xs font-semibold text-on-accent shadow-sm"
                                        aria-hidden="true"
                                    >
                                        {brandInitial}
                                    </span>
                                    <span className="text-[15px] font-semibold tracking-[-0.2px] text-ink">
                                        {brand.name}
                                    </span>
                                </>
                            )}
                            <span className="rounded-sm border border-border bg-subtle px-1.5 font-mono text-[11px] leading-4 text-ink-secondary">
                                v{version}
                            </span>
                        </Link>

                        <button
                            type="button"
                            onClick={() => setMobileDrawerOpen(false)}
                            aria-label="Close navigation drawer"
                            className="ml-auto grid h-9 w-9 place-items-center rounded-md text-ink-secondary hover:bg-subtle hover:text-ink cursor-pointer"
                        >
                            <X className="h-[18px] w-[18px]" strokeWidth={1.75} aria-hidden="true" />
                        </button>
                    </div>

                    {renderSiteSwitcher(true)}
                    {renderNavList(true)}

                    <div className="shrink-0 border-t border-border px-4 pb-6 pt-3">
                        <div className="flex items-center gap-2 px-0.5 pb-3 font-mono text-xs text-ink-muted">
                            <span className="h-1.5 w-1.5 rounded-full bg-published" aria-hidden="true" />
                            <span>
                                {nav.git.branch} · {nav.git.syncedLabel}
                            </span>
                        </div>
                        <div className="flex items-center gap-2.5">
                            <span
                                className="grid h-9 w-9 shrink-0 place-items-center rounded-full border border-border bg-subtle text-xs font-semibold text-ink-secondary"
                                aria-hidden="true"
                            >
                                {user?.initials ?? 'U'}
                            </span>
                            <div className="min-w-0 flex-1 leading-[18px]">
                                <div className="truncate text-sm font-medium text-ink">
                                    {user?.name ?? 'Signed in'}
                                </div>
                                <div className="truncate text-xs text-ink-muted">
                                    {user?.primaryRole ?? 'Editor'}
                                </div>
                            </div>

                            <div
                                role="group"
                                aria-label="Theme preference"
                                className="inline-flex shrink-0 rounded-md border border-border bg-subtle p-0.5"
                            >
                                {THEME_OPTIONS.map(({ value, label, icon: Icon }) => {
                                    const active = theme === value;
                                    return (
                                        <button
                                            key={value}
                                            type="button"
                                            onClick={() => setTheme(value)}
                                            aria-label={`Use ${label} theme`}
                                            aria-pressed={active}
                                            className={cn(
                                                'grid h-[30px] w-8 place-items-center rounded-sm transition-colors cursor-pointer',
                                                active
                                                    ? 'bg-surface text-ink shadow-sm'
                                                    : 'text-ink-muted hover:text-ink',
                                            )}
                                        >
                                            <Icon className="h-[15px] w-[15px]" strokeWidth={1.75} aria-hidden="true" />
                                        </button>
                                    );
                                })}
                            </div>
                        </div>
                    </div>
                </SheetContent>
            </Sheet>

            {/* Main Studio Workspace Column */}
            <div className="relative flex min-w-0 flex-1 flex-col">
                {(() => {
                    const userMenu = (
                        <DropdownMenu>
                            <DropdownMenuTrigger asChild>
                                <button
                                    type="button"
                                    aria-label={
                                        user ? `Account menu for ${user.name}` : 'Account menu'
                                    }
                                    className="hidden h-7 w-7 shrink-0 place-items-center rounded-full border border-border bg-subtle text-[11px] font-semibold text-ink-secondary transition-colors hover:border-border-strong hover:text-ink lg:grid cursor-pointer"
                                >
                                    {user?.initials ?? 'U'}
                                </button>
                            </DropdownMenuTrigger>
                            <DropdownMenuContent align="end" className="w-[240px]">
                                {user && (
                                    <>
                                        <div className="px-2.5 py-2">
                                            <div className="truncate text-[13px] font-semibold text-ink">
                                                {user.name}
                                            </div>
                                            <div className="truncate font-mono text-[11px] text-ink-muted">
                                                {user.email}
                                            </div>
                                            <div className="mt-1 inline-flex rounded-sm border border-border bg-subtle px-1.5 py-0.5 text-[11px] font-medium text-ink-secondary">
                                                {user.primaryRole}
                                            </div>
                                        </div>
                                        <DropdownMenuSeparator />
                                    </>
                                )}
                                <div className="px-2.5 py-1.5">
                                    <div className="mb-1.5 text-[11px] font-medium uppercase tracking-[0.6px] text-ink-muted">
                                        Appearance
                                    </div>
                                    <div
                                        role="group"
                                        aria-label="Theme preference"
                                        className="grid grid-cols-3 rounded-md border border-border bg-subtle p-0.5"
                                    >
                                        {THEME_OPTIONS.map(({ value, label, icon: Icon }) => {
                                            const active = theme === value;
                                            return (
                                                <button
                                                    key={value}
                                                    type="button"
                                                    onClick={() => setTheme(value)}
                                                    aria-pressed={active}
                                                    className={cn(
                                                        'inline-flex h-7 items-center justify-center gap-1 rounded-sm text-xs font-medium transition-colors cursor-pointer',
                                                        active
                                                            ? 'bg-surface text-ink shadow-sm'
                                                            : 'text-ink-muted hover:text-ink',
                                                    )}
                                                >
                                                    <Icon
                                                        className="h-3.5 w-3.5"
                                                        strokeWidth={1.75}
                                                        aria-hidden="true"
                                                    />
                                                    <span>{label}</span>
                                                </button>
                                            );
                                        })}
                                    </div>
                                </div>
                                <DropdownMenuSeparator />
                                <DropdownMenuItem
                                    onSelect={handleSignOut}
                                    destructive
                                    className="gap-2"
                                >
                                    <LogOut
                                        className="h-3.5 w-3.5"
                                        strokeWidth={1.75}
                                        aria-hidden="true"
                                    />
                                    <span>Sign out</span>
                                </DropdownMenuItem>
                            </DropdownMenuContent>
                        </DropdownMenu>
                    );

                    if (customTopBar) {
                        return (
                            <header className="sticky top-0 z-20 flex h-[var(--topbar-height)] shrink-0 items-center border-b border-border bg-surface px-3 lg:px-5">
                                {customTopBar({
                                    openCommandPalette: () => setPaletteOpen(true),
                                    openMobileNav: () => setMobileDrawerOpen(true),
                                    userMenu,
                                })}
                            </header>
                        );
                    }

                    return (
                        <header className="sticky top-0 z-20 flex h-[var(--topbar-height)] shrink-0 items-center gap-3 border-b border-border bg-surface px-4 lg:gap-4 lg:px-6">
                            {/* Mobile Hamburger */}
                            <button
                                type="button"
                                onClick={() => setMobileDrawerOpen(true)}
                                aria-label="Open navigation menu"
                                className="grid h-9 w-9 shrink-0 place-items-center rounded-md border border-border bg-surface text-ink-secondary hover:bg-subtle hover:text-ink lg:hidden cursor-pointer"
                            >
                                <Menu
                                    className="h-[18px] w-[18px]"
                                    strokeWidth={1.75}
                                    aria-hidden="true"
                                />
                            </button>

                            {/* Mobile Title */}
                            <span className="truncate text-[15px] font-semibold text-ink lg:hidden">
                                {currentTitle}
                            </span>

                            {/* Desktop Breadcrumbs */}
                            <nav
                                aria-label="Breadcrumb"
                                className="hidden min-w-0 items-center gap-1.5 text-[13px] text-ink-muted lg:flex"
                            >
                                {breadcrumbs.map((crumb, idx) => {
                                    const isLast = idx === breadcrumbs.length - 1;
                                    return (
                                        <React.Fragment key={`${crumb.label}-${idx}`}>
                                            {idx > 0 && (
                                                <ChevronRight
                                                    className="h-3.5 w-3.5 shrink-0 text-ink-muted"
                                                    strokeWidth={1.75}
                                                    aria-hidden="true"
                                                />
                                            )}
                                            {isLast || !crumb.href ? (
                                                <span
                                                    className={cn(
                                                        'truncate',
                                                        isLast && 'font-medium text-ink',
                                                    )}
                                                >
                                                    {crumb.label}
                                                </span>
                                            ) : (
                                                <Link
                                                    href={crumb.href}
                                                    className="truncate text-ink-muted transition-colors hover:text-ink"
                                                >
                                                    {crumb.label}
                                                </Link>
                                            )}
                                        </React.Fragment>
                                    );
                                })}
                            </nav>

                            {/* Right Side Controls */}
                            <div className="ml-auto flex items-center gap-2.5 lg:gap-3">
                                {topBarActions}

                                {/* Desktop Search Pill (`Cmd+K`) */}
                                <button
                                    type="button"
                                    onClick={() => setPaletteOpen(true)}
                                    aria-label="Open command palette"
                                    className="hidden h-8 w-[320px] items-center gap-2 rounded-md border border-border bg-canvas pl-2.5 pr-1.5 text-[13px] text-ink-muted transition-colors hover:border-border-strong hover:text-ink-secondary lg:flex cursor-pointer"
                                >
                                    <Search
                                        className="h-[15px] w-[15px] shrink-0"
                                        strokeWidth={1.75}
                                        aria-hidden="true"
                                    />
                                    <span className="flex-1 truncate text-left">
                                        Search entries, assets, settings…
                                    </span>
                                    <Kbd>⌘K</Kbd>
                                </button>

                                {/* Mobile Search Icon Button */}
                                <button
                                    type="button"
                                    onClick={() => setPaletteOpen(true)}
                                    aria-label="Search"
                                    className="grid h-9 w-9 place-items-center rounded-md border border-border bg-surface text-ink-secondary hover:bg-subtle lg:hidden cursor-pointer"
                                >
                                    <Search
                                        className="h-[18px] w-[18px]"
                                        strokeWidth={1.75}
                                        aria-hidden="true"
                                    />
                                </button>

                                {mobileAction && <div className="lg:hidden">{mobileAction}</div>}

                                {userMenu}
                            </div>
                        </header>
                    );
                })()}

                <main
                    className={cn(
                        noMainScroll
                            ? 'flex min-h-0 flex-1 flex-col overflow-hidden'
                            : 'flex-1 overflow-y-auto px-4 pb-20 pt-6 lg:px-8 lg:pb-24 lg:pt-7',
                        contentClassName,
                    )}
                >
                    {children}
                </main>
            </div>

            <CommandPalette open={paletteOpen} onOpenChange={setPaletteOpen} />
        </div>
    );
}
