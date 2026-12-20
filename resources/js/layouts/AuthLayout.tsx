import type { ReactNode } from 'react';
import { usePage } from '@inertiajs/react';
import { StokeLogo, shouldUseStokeLogo } from '@/components/studio/StokeLogo';
import { useFlashToasts } from '@/hooks/useFlashToasts';
import type { SharedPageProps } from '@/types/inertia';

export interface AuthLayoutProps {
    variant?: 'login' | 'setup';
    siteName?: string;
    siteDomain?: string;
    siteMonogram?: string;
    heading?: string;
    routeLabel?: string;
    belowCard?: ReactNode;
    footer?: ReactNode;
    children: ReactNode;
}

/**
 * Centered chrome-free authentication & first-run setup layout matching Paraframe
 * `frame:cie9v3b3je` (`variant="login"`, 400px card) and `frame:al6v6pa7k2`
 * (`variant="setup"`, 56px top bar + 480px card).
 */
export function AuthLayout({
    variant = 'login',
    siteName,
    siteDomain,
    siteMonogram,
    heading,
    routeLabel,
    belowCard,
    footer,
    children,
}: AuthLayoutProps) {
    const page = usePage<SharedPageProps>();
    useFlashToasts(page.flash, page.props.flash);
    const brand = page.props.brand ?? {
        name: 'Stoke',
        accentHex: '',
        cpPrefix: '/cp',
        version: '0.1.0',
    };
    const activeSite = page.props.activeSite;

    const resolvedSiteName = siteName ?? activeSite?.name ?? brand.name;
    const resolvedDomain = siteDomain ?? activeSite?.domain ?? 'localhost';
    const resolvedMonogram =
        siteMonogram ??
        activeSite?.monogram ??
        resolvedSiteName
            .split(/\s+/)
            .filter(Boolean)
            .slice(0, 2)
            .map((part) => part[0]?.toUpperCase() ?? '')
            .join('')
            .padEnd(1, 'S');
    const brandInitial = brand.name.trim().charAt(0).toUpperCase() || 'S';
    const useStokeLogo = shouldUseStokeLogo(brand);
    const version = brand.version ?? '0.1.0';

    if (variant === 'setup') {
        return (
            <div className="flex min-h-screen flex-col bg-canvas text-ink">
                <header className="flex h-14 shrink-0 items-center gap-2.5 px-6">
                    {useStokeLogo ? (
                        <StokeLogo variant="logo" className="h-7 w-auto" />
                    ) : (
                        <>
                            <span
                                className="grid h-7 w-7 place-items-center rounded-sm bg-accent text-xs font-semibold text-on-accent shadow-sm"
                                aria-hidden="true"
                            >
                                {brandInitial}
                            </span>
                            <span className="text-sm font-semibold tracking-[-0.2px] text-ink">
                                {brand.name}
                            </span>
                        </>
                    )}
                    <span className="rounded-sm border border-border bg-subtle px-1.5 font-mono text-[11px] leading-4 text-ink-secondary">
                        v{version}
                    </span>
                    {routeLabel && (
                        <span className="ml-auto font-mono text-xs text-ink-muted">
                            {routeLabel}
                        </span>
                    )}
                </header>

                <main className="flex flex-1 flex-col items-center justify-center px-4 pb-14 pt-6">
                    <section className="w-full max-w-[480px] rounded-lg border border-border bg-surface p-8 shadow-md">
                        {children}
                    </section>
                    {footer && (
                        <div className="mt-5 w-full max-w-[480px] text-center text-[12.5px] text-ink-muted">
                            {footer}
                        </div>
                    )}
                </main>
            </div>
        );
    }

    return (
        <div className="flex min-h-screen flex-col items-center bg-canvas px-4 pt-[10vh] text-ink">
            <div className="mb-6 flex flex-col items-center text-center">
                <div
                    className="mb-4 grid h-11 w-11 place-items-center rounded-[10px] border border-border-strong bg-surface text-[15px] font-semibold tracking-[0.3px] text-ink-secondary shadow-sm"
                    aria-hidden="true"
                >
                    {resolvedMonogram}
                </div>
                <h1 className="text-xl font-semibold leading-[1.3] tracking-[-0.01em] text-ink">
                    {heading ?? `Sign in to ${resolvedSiteName}`}
                </h1>
                <p className="mt-1 font-mono text-xs text-ink-muted">{resolvedDomain}</p>
            </div>

            <main className="w-full max-w-[400px] rounded-lg border border-border bg-surface p-8 shadow-md">
                {children}
            </main>

            {belowCard && <div className="mt-5 text-[13px] text-ink-secondary">{belowCard}</div>}

            <footer className="mt-auto pb-7 pt-8 font-mono text-xs text-ink-muted tabular-nums">
                {footer ?? `Powered by ${brand.name}`}
            </footer>
        </div>
    );
}
