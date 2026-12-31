import { ExternalLink } from 'lucide-react';
import { cn } from '@/lib/utils';
import type { SharedSite } from '@/types/inertia';

export interface ViewSiteLinkProps {
    site: SharedSite;
    className?: string;
}

/** Readable address of a homepage: `fieldnotes.dev/fr` for both absolute URLs and same-host paths. */
function displayAddress(homeUrl: string): string {
    const url = new URL(homeUrl, window.location.origin);
    return `${url.host}${url.pathname}`.replace(/\/+$/, '');
}

/**
 * Top-bar link to the active site's public homepage, opened in a new tab
 * (`frame:6cwhoevqss` desktop; `frame:lq6v0m3gq4` mobile, icon only below `lg`).
 */
export function ViewSiteLink({ site, className }: ViewSiteLinkProps) {
    const homeUrl = site.homeUrl || site.urlPrefix || '/';
    const address = displayAddress(homeUrl);

    return (
        <a
            href={homeUrl}
            target="_blank"
            rel="noopener noreferrer"
            title={`Opens ${address} in a new tab`}
            aria-label={`View site, ${address} (opens in a new tab)`}
            className={cn(
                'inline-flex h-9 w-9 shrink-0 items-center justify-center gap-[5px] whitespace-nowrap rounded-md text-xs font-medium text-ink-muted transition-colors hover:bg-subtle hover:text-ink lg:h-6 lg:w-auto lg:rounded-sm lg:px-1.5 lg:text-ink-secondary',
                className,
            )}
        >
            <span className="hidden lg:inline">View site</span>
            <ExternalLink
                className="h-4 w-4 shrink-0 lg:h-3 lg:w-3"
                strokeWidth={1.75}
                aria-hidden="true"
            />
        </a>
    );
}
