import { Head, Link, usePage } from '@inertiajs/react';
import { ArrowLeft, Lock } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { StudioLayout, type StudioNavSection } from '@/layouts/StudioLayout';
import type { SharedPageProps } from '@/types/inertia';

export interface ForbiddenPageProps {
    resource?: string;
    permission?: string;
    permissionLabel?: string;
    roleSummary?: string;
    detail?: string | null;
    backUrl?: string;
    backLabel?: string;
    lockedSection?: StudioNavSection | null;
}

/**
 * Control Panel 403 Forbidden state (`T4.3`) matching Paraframe `frame:hl73lfm6qf`.
 * Keeps the Studio shell intact while showing the restricted rail item greyed with a lock.
 */
export default function Forbidden({
    resource = 'this area',
    permission = 'access',
    permissionLabel,
    roleSummary,
    detail,
    backUrl,
    backLabel,
    lockedSection,
}: ForbiddenPageProps) {
    const page = usePage<SharedPageProps>();
    const cpPrefix = page.props.brand?.cpPrefix || '/cp';
    const user = page.props.auth?.user;
    const navCollections = page.props.nav?.collections ?? [];

    const resolvedRole = roleSummary ?? user?.primaryRole ?? 'Editor';
    const resolvedPermLabel = permissionLabel ?? permission.replace(/[._]/g, ' ');
    const resolvedBackUrl =
        backUrl ??
        (navCollections.length > 0
            ? `${cpPrefix}/collections/${navCollections[0].handle}`
            : cpPrefix);
    const resolvedBackLabel =
        backLabel ?? (navCollections.length > 0 ? navCollections[0].title : 'Home');

    return (
        <StudioLayout
            breadcrumbs={[{ label: resource }]}
            lockedSections={lockedSection ? [lockedSection] : []}
            contentClassName="grid place-items-center py-6 pb-24"
        >
            <Head title={`Access denied — ${resource}`} />

            <section
                id="forbidden-state"
                className="flex max-w-[420px] flex-col items-center text-center"
            >
                <div
                    className="mb-5 grid h-11 w-11 place-items-center rounded-md border border-border bg-surface text-ink-secondary shadow-sm"
                    aria-hidden="true"
                >
                    <Lock className="h-5 w-5" strokeWidth={1.5} />
                </div>

                <h1 className="text-xl font-semibold leading-[26px] tracking-[-0.2px] text-ink">
                    You don&rsquo;t have access to {resource}
                </h1>

                <p className="mb-6 mt-2 text-sm leading-[21px] text-ink-secondary">
                    {detail ??
                        `Your role (${resolvedRole}) does not include access to ${resource}. Ask an admin for the ${resolvedPermLabel} permission.`}
                </p>

                <Button variant="outline" asChild>
                    <Link href={resolvedBackUrl}>
                        <ArrowLeft className="h-4 w-4" strokeWidth={1.75} aria-hidden="true" />
                        <span>Back to {resolvedBackLabel}</span>
                    </Link>
                </Button>

                <div className="mt-4 font-mono text-[11px] text-ink-muted">
                    403 · {permission}
                </div>
            </section>
        </StudioLayout>
    );
}
