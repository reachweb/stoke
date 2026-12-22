import * as React from 'react';
import { Loader2, Trash2 } from 'lucide-react';
import { toast } from 'sonner';
import {
    countHolders,
    FormErrorBanner,
    HolderIcon,
    holderKey,
    holderLabel,
    joinWords,
    pluralize,
} from '@/components/taxonomies/shared';
import {
    AlertDialog,
    AlertDialogAction,
    AlertDialogCancel,
    AlertDialogContent,
    AlertDialogDescription,
    AlertDialogFooter,
    AlertDialogHeader,
    AlertDialogTitle,
} from '@/components/ui/alert-dialog';
import { Checkbox } from '@/components/ui/checkbox';
import { Kbd } from '@/components/ui/kbd';
import { useSuspendSaveShortcut } from '@/hooks/useHotkeys';
import { collectionIcon } from '@/lib/collectionIcon';
import { buildJsonHeaders, cpFetch } from '@/lib/csrf';
import type { TermBacklink, TermEditorPayload, TermHolder } from '@/types/blueprint';

const VISIBLE_ENTRIES = 4;

export interface TermDeleteTarget {
    slug: string;
    title: string;
    uri?: string | null;
    entryCount: number;
    /** Term JSON endpoint, read to list the entries that use the term. */
    editUrl: string;
}

type UsageEntry = Pick<TermBacklink, 'entryId' | 'title' | 'collection' | 'collectionTitle'>;

interface UsageSummary {
    /** Entries the user can view, without repeats. */
    entries: UsageEntry[];
    /** Entries using each selected term, by slug, including ones the user can't view. */
    counts: Record<string, number>;
    /** Distinct entries using the terms. */
    total: number;
    /** `false` when terms list only part of their entries, so `total` is a minimum. */
    exact: boolean;
}

interface DeleteFailure {
    message: string;
    /** Entry to open to fix it, when there is one. */
    link?: { label: string; url: string };
}

/** Something other than an entry uses the terms: no option in this dialog can delete them. */
interface DeleteBlock {
    /** The server's explanation, when it refused the delete. */
    message?: string;
    holders: TermHolder[];
}

function failureLink(label: string, url?: string): DeleteFailure['link'] {
    return url?.startsWith('/') && !url.startsWith('//') ? { label, url } : undefined;
}

/** `listed` has one item per term and entry, so entries repeat across terms. */
function summarizeUsage(
    counts: Record<string, number>,
    listed: Array<{ slug: string; entry: UsageEntry }>,
): UsageSummary {
    const byId = new Map(listed.map(({ entry }) => [entry.entryId, entry]));
    const values = Object.values(counts);
    const largest = Math.max(0, ...values);
    const complete = Object.entries(counts).every(
        ([slug, count]) => listed.filter((item) => item.slug === slug).length >= count,
    );
    return {
        entries: [...byId.values()],
        counts,
        total: Math.max(byId.size, largest),
        // With a single used term, its own count is the total even when entries are left out.
        exact: complete || values.filter((count) => count > 0).length <= 1,
    };
}

/** Reads every selected term, used or not: its count may have changed since the table loaded. */
async function loadUsage(
    targets: TermDeleteTarget[],
    signal: AbortSignal,
): Promise<{ usage: UsageSummary; holders: TermHolder[] }> {
    const payloads = await Promise.all(
        targets.map(async (target) => {
            const resp = await fetch(target.editUrl, {
                credentials: 'same-origin',
                headers: { Accept: 'application/json', 'X-Requested-With': 'XMLHttpRequest' },
                signal,
            });
            if (!resp.ok) throw new Error(`Usage request failed (${resp.status}).`);
            const body = (await resp.json()) as Pick<
                TermEditorPayload,
                'term' | 'usedBy' | 'usedByGlobals'
            >;
            return { ...body, slug: target.slug, count: body.term.entryCount };
        }),
    );
    const holders = new Map(
        payloads.flatMap((p) => p.usedByGlobals).map((holder) => [holderKey(holder), holder]),
    );
    return {
        usage: summarizeUsage(
            Object.fromEntries(payloads.map((p) => [p.slug, p.count])),
            payloads.flatMap((p) => p.usedBy.map((entry) => ({ slug: p.slug, entry }))),
        ),
        holders: [...holders.values()],
    };
}

/**
 * Confirms deleting one or more terms (`frame:o0vp1lrtod`). Terms in use list their entries and are
 * removed from them by default. The server refuses to delete a term that gained entries since the page
 * loaded, and the dialog then asks again with those entries listed. Terms used by a global,
 * another term or a field default can't be deleted at all, so the dialog links to those instead.
 */
export function DeleteTermsDialog({
    targets,
    bulkUrl,
    site,
    onClose,
    onDeleted,
    onCloseAutoFocus,
}: {
    targets: TermDeleteTarget[];
    bulkUrl: string;
    site: string;
    onClose: () => void;
    onDeleted: (slugs: string[]) => void;
    onCloseAutoFocus?: (event: Event) => void;
}) {
    const [usage, setUsage] = React.useState<UsageSummary | null>(null);
    const [loadingUsage, setLoadingUsage] = React.useState(false);
    const [removeLinks, setRemoveLinks] = React.useState(true);
    const [deleting, setDeleting] = React.useState(false);
    const [block, setBlock] = React.useState<DeleteBlock | null>(null);
    const [failure, setFailure] = React.useState<DeleteFailure | null>(null);

    const open = targets.length > 0;
    useSuspendSaveShortcut(open);

    React.useEffect(() => {
        setUsage(null);
        setBlock(null);
        setFailure(null);
        setRemoveLinks(true);
        if (targets.length === 0) {
            setLoadingUsage(false);
            return;
        }
        const controller = new AbortController();
        setLoadingUsage(true);
        loadUsage(targets, controller.signal)
            .catch(() => ({
                // The table's counts still tell the person what is at stake, and the server
                // refuses the delete when they turn out to be too low.
                usage: summarizeUsage(
                    Object.fromEntries(targets.map((t) => [t.slug, t.entryCount])),
                    [],
                ),
                holders: [],
            }))
            .then((next) => {
                if (controller.signal.aborted) return;
                setUsage(next.usage);
                if (next.holders.length > 0) setBlock({ holders: next.holders });
                setLoadingUsage(false);
            });
        return () => controller.abort();
    }, [targets]);

    const total = usage?.total ?? 0;
    const exact = usage?.exact ?? true;
    const inUse = total > 0;
    const single = targets.length === 1 ? targets[0] : null;
    const them = single ? 'it' : 'them';
    const visible = usage?.entries.slice(0, VISIBLE_ENTRIES) ?? [];
    const hiddenCount = total - visible.length;
    const usageCount = exact
        ? pluralize(total, 'entry', 'entries')
        : `At least ${pluralize(total, 'entry', 'entries')}`;

    const confirmDelete = async () => {
        if (deleting || !usage) return;
        setDeleting(true);
        setFailure(null);
        const slugs = targets.map((t) => t.slug);
        try {
            const resp = await cpFetch(bulkUrl, {
                method: 'POST',
                credentials: 'same-origin',
                headers: buildJsonHeaders(),
                body: JSON.stringify({
                    action: 'delete',
                    slugs,
                    site,
                    force: inUse,
                    removeLinks: inUse && removeLinks,
                    expectedUsage: usage.counts,
                }),
            });
            const body = (await resp.json().catch(() => ({}))) as {
                error?: string;
                message?: string;
                backlinks?: TermBacklink[];
                usage?: Record<string, number>;
                editUrl?: string;
                originEditUrl?: string;
                globals?: TermHolder[];
            };
            if (resp.status === 409 && body.error === 'backlinks_exist') {
                // More entries use the terms than the dialog said: show them and ask again.
                setUsage(
                    summarizeUsage(
                        body.usage ?? {},
                        (body.backlinks ?? []).flatMap((entry) =>
                            entry.termSlugs.map((slug) => ({ slug, entry })),
                        ),
                    ),
                );
                toast.warning('Entries started using this since the page loaded. Check them first.');
                return;
            }
            if (body.error === 'term_in_global') {
                setBlock({ message: body.message, holders: body.globals ?? [] });
                return;
            }
            if (!resp.ok) {
                setFailure({
                    message: body.message || `Delete failed (${resp.status}).`,
                    link:
                        body.error === 'term_inherited'
                            ? failureLink('Open the original entry', body.originEditUrl)
                            : failureLink('Open the entry', body.editUrl),
                });
                return;
            }
            toast.success(body.message || `Deleted ${pluralize(slugs.length, 'term', 'terms')}.`);
            onDeleted(slugs);
        } catch {
            setFailure({ message: 'Network error while deleting. Try again.' });
        } finally {
            setDeleting(false);
        }
    };

    return (
        <AlertDialog
            open={open}
            onOpenChange={(next) => {
                if (!next && !deleting) onClose();
            }}
        >
            <AlertDialogContent onCloseAutoFocus={onCloseAutoFocus}>
                <AlertDialogHeader className="min-w-0">
                    <div className="flex items-start gap-3.5">
                        <span
                            className="grid h-9 w-9 shrink-0 place-items-center rounded-md border border-danger-border bg-danger-soft text-danger"
                            aria-hidden="true"
                        >
                            <Trash2 className="h-4 w-4" strokeWidth={1.75} />
                        </span>
                        <div className="min-w-0 flex-1 space-y-1.5">
                            <AlertDialogTitle>
                                {block
                                    ? `Can’t delete ${single ? `“${single.title}”` : 'these terms'}`
                                    : single
                                      ? `Delete “${single.title}”?`
                                      : `Delete ${targets.length} terms?`}
                            </AlertDialogTitle>
                            <AlertDialogDescription>
                                {block ? (
                                    (block.message ??
                                    `${joinWords(countHolders(block.holders))} ${block.holders.length === 1 ? 'uses' : 'use'} ${them}. Remove ${them} there first.`)
                                ) : (
                                    <>
                                        {single?.uri ? (
                                            <>
                                                This removes the term and its page at{' '}
                                                <code className="rounded-sm border border-border bg-subtle px-1.5 py-0.5 font-mono text-xs text-ink">
                                                    {single.uri}
                                                </code>
                                                .
                                            </>
                                        ) : single ? (
                                            'This removes the term.'
                                        ) : (
                                            'This removes the terms and their pages.'
                                        )}{' '}
                                        {!usage
                                            ? null
                                            : inUse
                                              ? `${usageCount} ${total === 1 && exact ? 'uses' : 'use'} ${them}${visible.length > 0 ? ':' : '.'}`
                                              : `No entries use ${them}.`}
                                    </>
                                )}
                            </AlertDialogDescription>
                        </div>
                    </div>
                </AlertDialogHeader>

                {block && block.holders.length > 0 && (
                    <ul
                        aria-label="Used by"
                        className="min-w-0 divide-y divide-border-row overflow-hidden rounded-md border border-border sm:ml-[50px]"
                    >
                        {block.holders.map((holder) => (
                            <li key={holderKey(holder)}>
                                <a
                                    href={holder.editUrl}
                                    className="flex items-center gap-2 px-3 py-2 text-[13px] font-medium text-ink transition-colors hover:bg-subtle focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-border-focus"
                                >
                                    <HolderIcon kind={holder.kind} />
                                    <span className="min-w-0 flex-1 truncate">
                                        {holderLabel(holder, block.holders)}
                                    </span>
                                    {!single && (
                                        <span className="shrink-0 font-mono text-xs font-normal text-ink-muted">
                                            {holder.termSlugs.join(', ')}
                                        </span>
                                    )}
                                </a>
                            </li>
                        ))}
                    </ul>
                )}

                {!block && (inUse || loadingUsage) && (
                    <div className="min-w-0 space-y-3 sm:pl-[50px]">
                        {loadingUsage ? (
                            <div
                                role="status"
                                className="flex items-center gap-2 rounded-md border border-border px-3 py-2.5 text-[13px] text-ink-muted"
                            >
                                <Loader2 className="h-3.5 w-3.5 animate-spin" aria-hidden="true" />
                                <span>Checking which entries use {them}…</span>
                            </div>
                        ) : (
                            visible.length > 0 && (
                                <ul
                                    aria-label="Entries using this"
                                    className="divide-y divide-border-row overflow-hidden rounded-md border border-border"
                                >
                                    {visible.map((entry) => {
                                        const Icon = collectionIcon(entry.collection);
                                        return (
                                            <li
                                                key={entry.entryId}
                                                className="flex items-center justify-between gap-3 px-3 py-2 text-[13px]"
                                            >
                                                <span className="flex min-w-0 items-center gap-2 font-medium text-ink">
                                                    <Icon
                                                        className="h-3.5 w-3.5 shrink-0 text-ink-muted"
                                                        strokeWidth={1.75}
                                                        aria-hidden="true"
                                                    />
                                                    <span className="truncate">{entry.title}</span>
                                                </span>
                                                <span className="shrink-0 text-xs text-ink-muted">
                                                    {entry.collectionTitle}
                                                </span>
                                            </li>
                                        );
                                    })}
                                    {(hiddenCount > 0 || !exact) && (
                                        <li className="bg-canvas py-2 pl-[34px] pr-3 text-[13px] text-ink-secondary">
                                            {exact
                                                ? `and ${pluralize(hiddenCount, 'more entry', 'more entries')}`
                                                : 'and more entries'}
                                        </li>
                                    )}
                                </ul>
                            )
                        )}

                        {inUse && (
                            <div className="flex items-start gap-2.5">
                                <Checkbox
                                    id="delete-terms-remove-links"
                                    aria-describedby="delete-terms-remove-links-help"
                                    checked={removeLinks}
                                    onCheckedChange={(checked) => setRemoveLinks(Boolean(checked))}
                                    disabled={deleting}
                                    className="mt-[3px]"
                                />
                                <div>
                                    <label
                                        htmlFor="delete-terms-remove-links"
                                        className="cursor-pointer select-none text-[13px] text-ink"
                                    >
                                        Also remove {them} from{' '}
                                        {!exact
                                            ? 'every entry'
                                            : total === 1
                                              ? 'that entry'
                                              : `all ${total} entries`}
                                    </label>
                                    <p
                                        id="delete-terms-remove-links-help"
                                        className="mt-0.5 text-[12.5px] text-ink-secondary"
                                    >
                                        Otherwise{' '}
                                        {exact && total === 1 ? 'it keeps' : 'they keep'}{' '}
                                        {single
                                            ? 'a term that no longer exists.'
                                            : 'terms that no longer exist.'}
                                    </p>
                                </div>
                            </div>
                        )}
                    </div>
                )}

                {!block && failure && (
                    <FormErrorBanner>
                        {failure.message}
                        {failure.link && (
                            <>
                                {' '}
                                <a
                                    href={failure.link.url}
                                    className="font-medium underline underline-offset-2"
                                >
                                    {failure.link.label}
                                </a>
                            </>
                        )}
                    </FormErrorBanner>
                )}

                <AlertDialogFooter>
                    <AlertDialogCancel disabled={deleting} className="gap-2">
                        <span>{block ? 'Close' : 'Cancel'}</span>
                        <Kbd>Esc</Kbd>
                    </AlertDialogCancel>
                    {!block && (
                        <AlertDialogAction
                            variant="destructive"
                            disabled={deleting || !usage}
                            onClick={(event) => {
                                event.preventDefault();
                                void confirmDelete();
                            }}
                            className="gap-1.5"
                        >
                            <Trash2 className="h-3.5 w-3.5" aria-hidden="true" />
                            <span>
                                {deleting
                                    ? 'Deleting…'
                                    : single || targets.length === 0
                                      ? 'Delete term'
                                      : `Delete ${targets.length} terms`}
                            </span>
                        </AlertDialogAction>
                    )}
                </AlertDialogFooter>
            </AlertDialogContent>
        </AlertDialog>
    );
}
