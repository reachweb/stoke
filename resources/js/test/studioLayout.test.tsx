import { fireEvent, render, screen, within } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { Button } from '@/components/ui/button';
import { Dialog, DialogContent, DialogDescription, DialogTitle } from '@/components/ui/dialog';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import { TooltipProvider } from '@/components/ui/tooltip';
import {
    dispatchFlashToast,
    resetFlashToastsForTests,
    setFlashHistoryRestore,
} from '@/hooks/useFlashToasts';
import { setTheme } from '@/hooks/useTheme';
import { AuthLayout } from '@/layouts/AuthLayout';
import { StudioLayout } from '@/layouts/StudioLayout';
import Dashboard from '@/pages/Dashboard';
import type { SharedBrand, SharedPageProps } from '@/types/inertia';

const mockVisit = vi.fn();
const mockPost = vi.fn();
const mockReload = vi.fn();
const mockToastSuccess = vi.fn();
const mockToastError = vi.fn();
let currentMockFlash: Record<string, unknown> = {};
let currentMockPropFlash: Record<string, unknown> = {};
let currentMockBrand: SharedBrand = {
    name: 'Stoke',
    logoSvg: null,
    accentHex: '#1B1B1F',
    cpPrefix: '/cp',
    version: '0.1.0',
};
let currentMockUser = {
    id: 1,
    name: 'Theo Brennan',
    email: 'theo@fieldnotes.dev',
    initials: 'TB',
    isSuperAdmin: true,
    roles: ['admin'],
    primaryRole: 'Admin',
    permissions: ['*'],
};
let currentMockNavOverride: SharedPageProps['nav'] | null | undefined = undefined;

function buildMockSharedProps(): SharedPageProps {
    const defaultNav: SharedPageProps['nav'] = {
        collections: [
            { handle: 'articles', title: 'Articles', entryCount: 42, routePattern: '/blog/{year}/{slug}' },
            { handle: 'pages', title: 'Pages', entryCount: 8, routePattern: '/{slug}' },
            { handle: 'changelog', title: 'Changelog', entryCount: 12, routePattern: '/changelog/{slug}' },
        ],
        taxonomies: [{ handle: 'tags', title: 'Tags', termCount: 14 }],
        globals: [{ handle: 'site', title: 'Site settings' }],
        navigationsCount: 2,
        assetsCount: 218,
        git: { enabled: true, isRepo: true, branch: 'main', ahead: 2, syncedLabel: 'synced 2m ago' },
    };
    return {
        brand: currentMockBrand,
        auth: {
            user: currentMockUser,
        },
        nav: (currentMockNavOverride === null
            ? undefined
            : (currentMockNavOverride ?? defaultNav)) as SharedPageProps['nav'],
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
        flash: currentMockPropFlash,
        aiPendingCount: 3,
        errors: {},
    };
}

vi.mock('sonner', () => ({
    toast: Object.assign(vi.fn(), {
        success: (...args: unknown[]) => mockToastSuccess(...args),
        error: (...args: unknown[]) => mockToastError(...args),
        warning: vi.fn(),
    }),
}));

vi.mock('@inertiajs/react', () => ({
    Head: ({ title }: { title?: string }) => <title>{title}</title>,
    Link: ({
        href,
        children,
        ...rest
    }: {
        href: string;
        children: React.ReactNode;
        [key: string]: unknown;
    }) => (
        <a href={href} {...rest}>
            {children}
        </a>
    ),
    usePage: () => ({ props: buildMockSharedProps(), flash: currentMockFlash }),
    router: {
        visit: (...args: unknown[]) => mockVisit(...args),
        post: (...args: unknown[]) => mockPost(...args),
        reload: (...args: unknown[]) => mockReload(...args),
    },
}));

describe('T4.2 StudioLayout, Dashboard & StudioPortalContext', () => {
    beforeEach(() => {
        window.localStorage.clear();
        document.documentElement.classList.remove('dark');
        setTheme('light');
        mockVisit.mockReset();
        mockPost.mockReset();
        mockReload.mockReset();
        mockToastSuccess.mockReset();
        mockToastError.mockReset();
        resetFlashToastsForTests();
        currentMockFlash = {};
        currentMockPropFlash = {};
        currentMockNavOverride = undefined;
        currentMockBrand = {
            name: 'Stoke',
            logoSvg: null,
            accentHex: '#1B1B1F',
            cpPrefix: '/cp',
            version: '0.1.0',
        };
        currentMockUser = {
            id: 1,
            name: 'Theo Brennan',
            email: 'theo@fieldnotes.dev',
            initials: 'TB',
            isSuperAdmin: true,
            roles: ['admin'],
            primaryRole: 'Admin',
            permissions: ['*'],
        };
    });

    it('renders StudioLayout and Dashboard in light and dark modes with accessible landmarks', () => {
        const { unmount } = render(
            <TooltipProvider>
                <Dashboard
                    greeting="Good afternoon, Theo"
                    dateLabel="FRIDAY, DECEMBER 18"
                    health={{
                        errors: 0,
                        warnings: 2,
                        brokenLinks: 2,
                        branch: 'main',
                        checkedLabel: '14 min ago',
                    }}
                    continueWriting={[
                        {
                            id: '1',
                            title: 'Winter release notes: v0.1.0',
                            collection: 'articles',
                            collectionTitle: 'Articles',
                            status: 'draft',
                            updatedLabel: '12 min ago',
                            url: '/cp/collections/articles/entries/1',
                        },
                    ]}
                    waitingForReview={[
                        {
                            id: 1,
                            entryId: '2',
                            title: 'Shipping a CMS on a single SQLite file',
                            collectionTitle: 'Articles',
                            isMcp: true,
                            mcpLabel: 'MCP Draft',
                            actorSummary: 'Articles · drafted by an agent via MCP',
                            updatedLabel: '2 h ago',
                            url: '/cp/ai-inbox',
                        },
                    ]}
                />
            </TooltipProvider>,
        );

        expect(screen.getByRole('heading', { name: 'Good afternoon, Theo' })).toBeInTheDocument();
        expect(screen.getByRole('navigation', { name: 'Primary studio navigation' })).toBeInTheDocument();
        expect(screen.getByRole('navigation', { name: 'Breadcrumb' })).toBeInTheDocument();
        expect(screen.getByText('Fieldnotes Journal')).toBeInTheDocument();
        expect(screen.getByText('MCP Draft')).toBeInTheDocument();
        expect(screen.getByText('Project health')).toBeInTheDocument();

        // On Home, no item in the studio rail is highlighted
        const railNav = screen.getByRole('navigation', { name: 'Primary studio navigation' });
        expect(railNav.querySelector('[aria-current="page"]')).toBeNull();

        // Home quick-create: ghost buttons first, primary button ("New Article") last, no "Create" label
        expect(screen.queryByText('Create')).not.toBeInTheDocument();
        const newPageLink = screen.getByRole('link', { name: 'New Page' });
        const newChangelogLink = screen.getByRole('link', { name: 'New Changelog entry' });
        const newArticleLink = screen.getByRole('link', { name: 'New Article' });
        expect(newPageLink.className).toContain('bg-transparent');
        expect(newChangelogLink.className).toContain('bg-transparent');
        expect(newArticleLink.className).toContain('bg-accent');
        const quickCreateLinks = [newPageLink, newChangelogLink, newArticleLink];
        expect(
            quickCreateLinks[0].compareDocumentPosition(quickCreateLinks[1]) &
                Node.DOCUMENT_POSITION_FOLLOWING,
        ).toBeTruthy();
        expect(
            quickCreateLinks[1].compareDocumentPosition(quickCreateLinks[2]) &
                Node.DOCUMENT_POSITION_FOLLOWING,
        ).toBeTruthy();

        unmount();

        // Single quick-create collection renders only the primary button
        const singleRender = render(
            <TooltipProvider>
                <Dashboard
                    quickCreate={[
                        {
                            handle: 'notes',
                            label: 'Note',
                            icon: 'article',
                            url: '/cp/collections/notes/create',
                        },
                    ]}
                />
            </TooltipProvider>,
        );
        const onlyNewNote = screen.getByRole('link', { name: 'New Note' });
        expect(onlyNewNote.className).toContain('bg-accent');
        expect(screen.queryByRole('link', { name: 'New Page' })).not.toBeInTheDocument();
        singleRender.unmount();

        // Dark mode smoke render
        setTheme('dark');
        expect(document.documentElement.classList.contains('dark')).toBe(true);
        render(
            <TooltipProvider>
                <StudioLayout breadcrumbs={[{ label: 'Home' }]} activeSection="home">
                    <div>Dark studio content</div>
                </StudioLayout>
            </TooltipProvider>,
        );
        expect(screen.getByText('Dark studio content')).toBeInTheDocument();
    });

    it('links to the active site homepage in a new tab, honouring an overridden site', () => {
        const { rerender } = render(
            <TooltipProvider>
                <StudioLayout>content</StudioLayout>
            </TooltipProvider>,
        );

        const link = screen.getByRole('link', {
            name: `View site, ${window.location.host} (opens in a new tab)`,
        });
        expect(link).toHaveAttribute('href', '/');
        expect(link).toHaveAttribute('target', '_blank');
        expect(link).toHaveAttribute('rel', 'noopener noreferrer');
        expect(link).toHaveTextContent('View site');

        rerender(
            <TooltipProvider>
                <StudioLayout
                    activeSiteOverride={{
                        handle: 'de',
                        name: 'Fieldnotes DE',
                        locale: 'de',
                        urlPrefix: '/',
                        domain: 'de.fieldnotes.dev',
                        homeUrl: 'https://de.fieldnotes.dev/',
                        monogram: 'FD',
                        isDefault: false,
                    }}
                >
                    content
                </StudioLayout>
            </TooltipProvider>,
        );
        expect(
            screen.getByRole('link', {
                name: 'View site, de.fieldnotes.dev (opens in a new tab)',
            }),
        ).toHaveAttribute('href', 'https://de.fieldnotes.dev/');
    });

    it('hands the homepage link to custom top bars instead of adding it to them', () => {
        const { rerender } = render(
            <TooltipProvider>
                <StudioLayout customTopBar={({ viewSiteLink }) => <div>{viewSiteLink}</div>}>
                    content
                </StudioLayout>
            </TooltipProvider>,
        );
        expect(screen.getByRole('link', { name: /^View site/ })).toBeInTheDocument();

        rerender(
            <TooltipProvider>
                <StudioLayout customTopBar={({ userMenu }) => <div>{userMenu}</div>}>
                    content
                </StudioLayout>
            </TooltipProvider>,
        );
        expect(screen.queryByRole('link', { name: /^View site/ })).not.toBeInTheDocument();
    });

    it('opens the mobile slide-in navigation drawer with user info and theme switcher', () => {
        render(
            <TooltipProvider>
                <StudioLayout breadcrumbs={[{ label: 'Articles' }]} activeSection="collections">
                    <div>Entries</div>
                </StudioLayout>
            </TooltipProvider>,
        );

        const hamburger = screen.getByRole('button', { name: 'Open navigation menu' });
        fireEvent.click(hamburger);

        expect(screen.getByRole('dialog')).toBeInTheDocument();
        expect(screen.getByText('Theo Brennan')).toBeInTheDocument();
        expect(screen.getByRole('button', { name: 'Use Dark theme' })).toBeInTheDocument();
    });

    it('mounts PopoverContent inside active Dialog StudioPortalContext root', () => {
        render(
            <Dialog open>
                <DialogContent>
                    <DialogTitle>Nested Modal</DialogTitle>
                    <DialogDescription>Tests portal containment</DialogDescription>
                    <Popover open>
                        <PopoverTrigger asChild>
                            <Button type="button">Open Popover</Button>
                        </PopoverTrigger>
                        <PopoverContent>Inside modal portal</PopoverContent>
                    </Popover>
                </DialogContent>
            </Dialog>,
        );

        const dialog = screen.getByRole('dialog', { name: 'Nested Modal' });
        const portalRoot = dialog.querySelector('[data-stoke-portal-root]');
        expect(portalRoot).not.toBeNull();
        expect(portalRoot?.textContent).toContain('Inside modal portal');
    });

    it('keeps unscoped admin nav items locked for collection-scoped wildcard grants and bridges Inertia v3 top-level flash', () => {
        currentMockUser = {
            id: 2,
            name: 'Sofia Marchetti',
            email: 'sofia@fieldnotes.dev',
            initials: 'SM',
            isSuperAdmin: false,
            roles: ['Author'],
            primaryRole: 'Author',
            permissions: ['*:articles', 'blueprints.manage:articles'],
        };
        currentMockFlash = {
            success: 'Welcome to Stoke, Sofia Marchetti!',
        };

        render(
            <TooltipProvider>
                <StudioLayout breadcrumbs={[{ label: 'Home' }]} activeSection="home">
                    <div>Scoped author view</div>
                </StudioLayout>
            </TooltipProvider>,
        );

        const blueprintsLink = screen.getByRole('link', { name: /Blueprints/i });
        const settingsLink = screen.getByRole('link', { name: /Settings/i });
        expect(blueprintsLink).toHaveAttribute('title', 'Requires the blueprints.manage permission');
        expect(settingsLink).toHaveAttribute('title', 'Requires the settings.manage permission');
        expect(mockToastSuccess).toHaveBeenCalledWith('Welcome to Stoke, Sofia Marchetti!');
    });

    it('renders the robin logo for default Stoke branding and preserves custom site monograms', () => {
        // Default Stoke brand: full robin+wordmark in expanded rail, accessible name "Stoke"
        const { unmount } = render(
            <TooltipProvider>
                <StudioLayout breadcrumbs={[{ label: 'Home' }]} activeSection="home">
                    <div>Default brand</div>
                </StudioLayout>
            </TooltipProvider>,
        );
        const homeLink = screen.getByRole('link', { name: 'Stoke' });
        expect(homeLink.querySelector('svg[data-stoke-logo="logo"]')).not.toBeNull();
        unmount();

        // Collapsed rail shows the robin mark alone with accessible link name "Stoke"
        const collapsed = render(
            <TooltipProvider>
                <StudioLayout breadcrumbs={[{ label: 'Home' }]} activeSection="home" collapseRail>
                    <div>Collapsed rail</div>
                </StudioLayout>
            </TooltipProvider>,
        );
        const collapsedLink = screen.getByRole('link', { name: 'Stoke' });
        expect(collapsedLink.querySelector('svg[data-stoke-logo="robin"]')).not.toBeNull();
        collapsed.unmount();

        // Setup AuthLayout header renders StokeLogo when default brand is active
        const setupRender = render(
            <AuthLayout variant="setup" routeLabel="/cp/setup">
                <div>Setup form</div>
            </AuthLayout>,
        );
        expect(setupRender.container.querySelector('svg[data-stoke-logo="logo"]')).not.toBeNull();
        setupRender.unmount();

        // Custom brand name falls back to monogram tile and name
        currentMockBrand = {
            name: 'Atelier CMS',
            logoSvg: null,
            accentHex: '#0F766E',
            cpPrefix: '/cp',
            version: '0.1.0',
        };
        const customNameRender = render(
            <TooltipProvider>
                <StudioLayout breadcrumbs={[{ label: 'Home' }]} activeSection="home">
                    <div>Custom brand</div>
                </StudioLayout>
            </TooltipProvider>,
        );
        expect(customNameRender.container.querySelector('svg[data-stoke-logo]')).toBeNull();
        expect(screen.getByText('Atelier CMS')).toBeInTheDocument();
        customNameRender.unmount();

        // Non-empty brand.logoSvg also disables the default Stoke robin logo
        currentMockBrand = {
            name: 'Stoke',
            logoSvg: '<svg></svg>',
            accentHex: '#1B1B1F',
            cpPrefix: '/cp',
            version: '0.1.0',
        };
        const customSvgRender = render(
            <TooltipProvider>
                <StudioLayout breadcrumbs={[{ label: 'Home' }]} activeSection="home">
                    <div>Custom logo svg</div>
                </StudioLayout>
            </TooltipProvider>,
        );
        expect(customSvgRender.container.querySelector('svg[data-stoke-logo]')).toBeNull();
        customSvgRender.unmount();
    });

    it('opens the Collections submenu by default and respects an explicit collapse preference', () => {
        window.localStorage.removeItem('stoke-collections-submenu-open');
        const first = render(
            <TooltipProvider>
                <StudioLayout breadcrumbs={[{ label: 'Home' }]} activeSection="home">
                    <div>Dashboard</div>
                </StudioLayout>
            </TooltipProvider>,
        );

        const nav = within(first.getByRole('navigation', { name: 'Primary studio navigation' }));
        const collapseBtn = nav.getByRole('button', { name: 'Collapse Collections' });
        expect(collapseBtn).toHaveAttribute('aria-expanded', 'true');
        expect(nav.getByRole('link', { name: /Articles/ })).toHaveAttribute(
            'href',
            '/cp/collections/articles',
        );

        // Collapsing persists 'false' so a subsequent render on Home stays collapsed.
        fireEvent.click(collapseBtn);
        expect(window.localStorage.getItem('stoke-collections-submenu-open')).toBe('false');
        expect(nav.queryByRole('link', { name: /Articles/ })).toBeNull();
        first.unmount();

        const second = render(
            <TooltipProvider>
                <StudioLayout breadcrumbs={[{ label: 'Home' }]} activeSection="home">
                    <div>Dashboard</div>
                </StudioLayout>
            </TooltipProvider>,
        );
        const secondNav = within(
            second.getByRole('navigation', { name: 'Primary studio navigation' }),
        );
        expect(
            secondNav.getByRole('button', { name: 'Expand Collections' }),
        ).toHaveAttribute('aria-expanded', 'false');
        expect(secondNav.queryByRole('link', { name: /Articles/ })).toBeNull();
        second.unmount();
    });

    it('bridges session-shared flash errors into Sonner toasts on AuthLayout', () => {
        currentMockPropFlash = {
            error: 'Your session expired. Please try again.',
        };

        render(
            <AuthLayout variant="login">
                <div>Sign in form</div>
            </AuthLayout>,
        );

        expect(mockToastError).toHaveBeenCalledWith('Your session expired. Please try again.');
    });

    it('emits consecutive identical flashes on a mounted layout while deduplicating partial reloads', () => {
        const firstFlash = { success: 'Entry saved.' };
        currentMockPropFlash = firstFlash;

        const { rerender } = render(
            <TooltipProvider>
                <StudioLayout breadcrumbs={[{ label: 'Articles' }]} activeSection="collections">
                    <div>Editor</div>
                </StudioLayout>
            </TooltipProvider>,
        );
        expect(mockToastSuccess).toHaveBeenCalledTimes(1);

        // Partial/live-prop reload preserves the exact same `props.flash` object reference -> no replay.
        rerender(
            <TooltipProvider>
                <StudioLayout breadcrumbs={[{ label: 'Articles' }]} activeSection="collections">
                    <div>Editor reloaded</div>
                </StudioLayout>
            </TooltipProvider>,
        );
        expect(mockToastSuccess).toHaveBeenCalledTimes(1);

        // Empty-flash visit resets cleanly without toasting.
        currentMockPropFlash = {};
        rerender(
            <TooltipProvider>
                <StudioLayout breadcrumbs={[{ label: 'Articles' }]} activeSection="collections">
                    <div>Editor empty</div>
                </StudioLayout>
            </TooltipProvider>,
        );
        expect(mockToastSuccess).toHaveBeenCalledTimes(1);

        // Fresh identical flash after empty visit toasts again.
        currentMockPropFlash = { success: 'Entry saved.' };
        rerender(
            <TooltipProvider>
                <StudioLayout breadcrumbs={[{ label: 'Articles' }]} activeSection="collections">
                    <div>Editor saved 2</div>
                </StudioLayout>
            </TooltipProvider>,
        );
        expect(mockToastSuccess).toHaveBeenCalledTimes(2);

        // Consecutive identical flash (no empty visit in between, fresh visit object) also toasts.
        currentMockPropFlash = { success: 'Entry saved.' };
        rerender(
            <TooltipProvider>
                <StudioLayout breadcrumbs={[{ label: 'Articles' }]} activeSection="collections">
                    <div>Editor saved 3</div>
                </StudioLayout>
            </TooltipProvider>,
        );
        expect(mockToastSuccess).toHaveBeenCalledTimes(3);
    });

    it('suppresses stale props.flash on browser popstate history restores and deduplicates router.on(flash)', () => {
        // Simulate Back/Forward history restore carrying a deserialized props.flash object.
        window.dispatchEvent(new PopStateEvent('popstate'));
        const restoredFlash = { error: 'Stale history flash.' };
        currentMockPropFlash = restoredFlash;

        const { rerender, unmount } = render(
            <AuthLayout variant="login">
                <div>Restored sign in</div>
            </AuthLayout>,
        );
        expect(mockToastError).not.toHaveBeenCalled();

        // Even after a subsequent partial reload clears historyRestoreActive, the already-seen
        // restored object reference stays suppressed.
        setFlashHistoryRestore(false);
        rerender(
            <AuthLayout variant="login">
                <div>Restored sign in reloaded</div>
            </AuthLayout>,
        );
        expect(mockToastError).not.toHaveBeenCalled();

        // A genuinely new visit after history restore still displays its flash toast.
        currentMockPropFlash = { error: 'Fresh session expired error.' };
        rerender(
            <AuthLayout variant="login">
                <div>Fresh sign in</div>
            </AuthLayout>,
        );
        expect(mockToastError).toHaveBeenCalledTimes(1);
        expect(mockToastError).toHaveBeenCalledWith('Fresh session expired error.');
        unmount();

        // Native `page.flash` dispatched via `router.on('flash')` never double-toasts in `useFlashToasts`.
        const nativeFlashObj = { success: 'Native Inertia v3 flash.' };
        expect(dispatchFlashToast(nativeFlashObj)).toBe(true);
        expect(mockToastSuccess).toHaveBeenCalledTimes(1);

        currentMockPropFlash = {};
        currentMockFlash = nativeFlashObj;
        render(
            <TooltipProvider>
                <StudioLayout breadcrumbs={[{ label: 'Home' }]} activeSection="home">
                    <div>Native flash view</div>
                </StudioLayout>
            </TooltipProvider>,
        );
        expect(mockToastSuccess).toHaveBeenCalledTimes(1);
    });

    it('never claims synced, shows a branch, or renders a green dot without a Git repo across expanded rail, collapsed rail, and mobile drawer', () => {
        const scenarios: Array<{
            label: string;
            nav: SharedPageProps['nav'] | null;
        }> = [
            {
                label: 'backend non-repo payload',
                nav: {
                    collections: [],
                    taxonomies: [],
                    globals: [],
                    navigationsCount: 0,
                    assetsCount: 0,
                    git: {
                        enabled: false,
                        isRepo: false,
                        branch: '',
                        ahead: 0,
                        syncedLabel: 'local files',
                    },
                },
            },
            {
                label: 'non-repo payload with stale branch and synced label',
                nav: {
                    collections: [],
                    taxonomies: [],
                    globals: [],
                    navigationsCount: 0,
                    assetsCount: 0,
                    git: {
                        enabled: true,
                        isRepo: false,
                        branch: 'main',
                        ahead: 3,
                        syncedLabel: 'synced',
                    },
                },
            },
            {
                label: 'omitted nav fallback',
                nav: null,
            },
        ];

        for (const scenario of scenarios) {
            currentMockNavOverride = scenario.nav;

            // 1. Expanded rail + mobile drawer
            const expanded = render(
                <TooltipProvider>
                    <StudioLayout breadcrumbs={[{ label: 'Home' }]} activeSection="home">
                        <div>{scenario.label}</div>
                    </StudioLayout>
                </TooltipProvider>,
            );

            const railStatus = screen.getByTestId('rail-git-status');
            expect(railStatus).toHaveTextContent('local files');
            expect(railStatus.textContent).not.toMatch(/main|synced/i);
            expect(screen.getByTestId('rail-git-dot').className).not.toContain('bg-published');
            expect(screen.queryByText(/ahead/i)).not.toBeInTheDocument();

            // Open mobile drawer and verify its footer too
            fireEvent.click(screen.getByRole('button', { name: 'Open navigation menu' }));
            const mobileStatus = screen.getByTestId('mobile-git-status');
            expect(mobileStatus).toHaveTextContent('local files');
            expect(mobileStatus.textContent).not.toMatch(/main|synced/i);
            expect(screen.getByTestId('mobile-git-dot').className).not.toContain('bg-published');
            expanded.unmount();

            // 2. Collapsed rail (focusMode / collapseRail)
            const collapsed = render(
                <TooltipProvider>
                    <StudioLayout breadcrumbs={[{ label: 'Home' }]} activeSection="home" collapseRail>
                        <div>{scenario.label}</div>
                    </StudioLayout>
                </TooltipProvider>,
            );
            const collapsedDot = screen.getByTestId('collapsed-rail-git-dot');
            expect(collapsedDot).toHaveAttribute('aria-label', 'local files');
            expect(collapsedDot.className).not.toContain('bg-published');
            collapsed.unmount();
        }

        // 3. Real Git repository shows branch, status label, and green dot in all three views
        currentMockNavOverride = undefined;
        const repoExpanded = render(
            <TooltipProvider>
                <StudioLayout breadcrumbs={[{ label: 'Home' }]} activeSection="home">
                    <div>Real repo</div>
                </StudioLayout>
            </TooltipProvider>,
        );
        expect(screen.getByTestId('rail-git-status')).toHaveTextContent('main · synced 2m ago');
        expect(screen.getByTestId('rail-git-dot').className).toContain('bg-published');
        fireEvent.click(screen.getByRole('button', { name: 'Open navigation menu' }));
        expect(screen.getByTestId('mobile-git-status')).toHaveTextContent('main · synced 2m ago');
        expect(screen.getByTestId('mobile-git-dot').className).toContain('bg-published');
        repoExpanded.unmount();

        const repoCollapsed = render(
            <TooltipProvider>
                <StudioLayout breadcrumbs={[{ label: 'Home' }]} activeSection="home" collapseRail>
                    <div>Real repo collapsed</div>
                </StudioLayout>
            </TooltipProvider>,
        );
        const repoCollapsedDot = screen.getByTestId('collapsed-rail-git-dot');
        expect(repoCollapsedDot).toHaveAttribute('aria-label', 'main · synced 2m ago');
        expect(repoCollapsedDot.className).toContain('bg-published');
        repoCollapsed.unmount();
    });
});
