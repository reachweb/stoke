import * as React from 'react';
import { Link } from '@inertiajs/react';
import { ChevronRight, ExternalLink, Loader2, Lock, Trash2 } from 'lucide-react';
import { Controller, useForm as useRhfForm, type Path } from 'react-hook-form';
import { toast } from 'sonner';
import { BlueprintForm, getErrorMessageAtPath } from '@/components/fields/BlueprintForm';
import { FieldRenderer } from '@/components/fields/FieldRenderer';
import { FieldWrapper } from '@/components/fields/FieldWrapper';
import { slugifyText } from '@/components/fields/SlugField';
import { useSlideoutStack } from '@/components/studio/SlideoutStackContext';
import { StatusChip } from '@/components/studio/StatusChip';
import {
    countDirtyKeys,
    useSlideoutFieldContext,
} from '@/components/studio/useSlideoutFieldContext';
import type { TermDeleteTarget } from '@/components/taxonomies/DeleteTermsDialog';
import {
    countHolders,
    FormErrorBanner,
    HolderIcon,
    holderKey,
    holderLabel,
    joinWords,
    pluralize,
} from '@/components/taxonomies/shared';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Kbd } from '@/components/ui/kbd';
import { useSaveScope } from '@/hooks/useHotkeys';
import { applyServerErrorsToForm, createBlueprintAjvResolver } from '@/lib/blueprintResolver';
import { collectionIcon } from '@/lib/collectionIcon';
import { buildJsonHeaders, cpFetch } from '@/lib/csrf';
import { normalizeValidationErrors } from '@/lib/precognition';
import { cn } from '@/lib/utils';
import type {
    EntryFormValues,
    ResolvedFieldDef,
    TermEditorPayload,
    TermHolder,
} from '@/types/blueprint';

/** Most entries the server lists in `usedBy`. */
const MAX_LISTED_ENTRIES = 20;

/** Rendered beside the slug instead of in the Blueprint grid. */
const PROMOTED_HANDLES = ['title', 'slug'] as const;

export interface TermSlideoutBodyProps {
    layerId: string;
    depth: number;
    jsonUrl: string;
    /** Shown as `Opened from: …` when an entry is opened on top of the term. */
    taxonomyTitle: string;
    onSaved: () => void;
    onRequestDelete: (target: TermDeleteTarget, layerId: string, opener: HTMLElement) => void;
}

/** Term editor inside the shared slideout stack (`frame:2goa7uwck5`). */
export function TermSlideoutBody({
    layerId,
    depth,
    jsonUrl,
    taxonomyTitle,
    onSaved,
    onRequestDelete,
}: TermSlideoutBodyProps) {
    const { updateLayer, requestClose, forcePopLayer, openEntrySlideout } = useSlideoutStack();
    const [payload, setPayload] = React.useState<TermEditorPayload | null>(null);
    const [loading, setLoading] = React.useState(true);
    const [loadError, setLoadError] = React.useState<string | null>(null);
    const [reloadKey, setReloadKey] = React.useState(0);
    const [saving, setSaving] = React.useState(false);
    const [conflict, setConflict] = React.useState(false);
    /** Server errors that belong to no field on screen. */
    const [formError, setFormError] = React.useState<string | null>(null);

    const allFields = React.useMemo<ResolvedFieldDef[]>(
        () => payload?.blueprint.sections.flatMap((s) => s.fields) ?? [],
        [payload],
    );
    const titleField = allFields.find((f) => f.handle === 'title');

    const resolver = React.useMemo(() => {
        if (!payload) return undefined;
        return createBlueprintAjvResolver<EntryFormValues>(allFields, payload.jsonSchema, {
            validateSlug: !payload.term.slugLocked,
        });
    }, [allFields, payload]);

    const form = useRhfForm<EntryFormValues>({
        resolver,
        defaultValues: {
            slug: '',
            status: 'published',
            publishedAt: null,
            blueprint: '',
            site: 'default',
            originId: null,
            data: {},
            bodyMarkdown: '',
        },
        shouldUnregister: false,
        mode: 'onSubmit',
        reValidateMode: 'onChange',
    });
    const resetForm = form.reset;

    React.useEffect(() => {
        const controller = new AbortController();
        setLoading(true);
        setLoadError(null);
        setConflict(false);
        setFormError(null);
        fetch(jsonUrl, {
            credentials: 'same-origin',
            headers: { Accept: 'application/json', 'X-Requested-With': 'XMLHttpRequest' },
            signal: controller.signal,
        })
            .then(async (resp) => {
                const body = (await resp.json().catch(() => ({}))) as TermEditorPayload & {
                    message?: string;
                };
                if (!resp.ok) {
                    throw new Error(body.message || `Failed to load the term (${resp.status}).`);
                }
                return body as TermEditorPayload;
            })
            .then((next) => {
                if (controller.signal.aborted) return;
                resetForm({
                    slug: next.term.slug,
                    status: 'published',
                    publishedAt: null,
                    blueprint: next.blueprint.key,
                    site: next.term.site,
                    originId: null,
                    data: { ...next.term.data },
                    bodyMarkdown: '',
                });
                setPayload(next);
                updateLayer(layerId, {
                    title: `Edit ${next.taxonomy.singularTitle} · ${next.term.title}`,
                    subtitle: next.term.sourcePath.replace(/^content\//, ''),
                    headerMeta: next.term.uri ? <PublicPageLink uri={next.term.uri} /> : undefined,
                });
            })
            .catch((err: unknown) => {
                if (controller.signal.aborted) return;
                setLoadError(err instanceof Error ? err.message : 'Failed to load the term.');
            })
            .finally(() => {
                if (!controller.signal.aborted) setLoading(false);
            });
        return () => controller.abort();
    }, [jsonUrl, layerId, reloadKey, resetForm, updateLayer]);

    const { isDirty, dirtyFields } = form.formState;
    const dirtyCount = isDirty
        ? Math.max(1, countDirtyKeys({ slug: dirtyFields.slug, data: dirtyFields.data }))
        : 0;

    const submitSave = React.useCallback(async (): Promise<boolean> => {
        if (!payload || !payload.canManage || saving) return false;
        window.dispatchEvent(new CustomEvent('stoke:flush-editors'));
        let succeeded = false;

        await form.handleSubmit(
            async (values) => {
                setSaving(true);
                setFormError(null);
                try {
                    const resp = await cpFetch(payload.updateUrl, {
                        method: 'PUT',
                        credentials: 'same-origin',
                        headers: buildJsonHeaders(),
                        body: JSON.stringify({
                            slug: values.slug,
                            data: values.data,
                            etag: payload.term.etag,
                        }),
                    });
                    const body = (await resp.json().catch(() => ({}))) as {
                        message?: string;
                        errors?: Record<string, string | string[]>;
                    };
                    if (resp.status === 422 && body.errors) {
                        const handles = new Set(allFields.map((f) => f.handle));
                        const fieldErrors: Record<string, string> = {};
                        const otherErrors: string[] = [];
                        for (const [path, message] of Object.entries(
                            normalizeValidationErrors(body.errors),
                        )) {
                            const [root, handle] = path.split('.');
                            if (path === 'slug' || (root === 'data' && handles.has(handle))) {
                                fieldErrors[path] = message;
                            } else {
                                otherErrors.push(message);
                            }
                        }
                        setFormError(otherErrors.join(' ') || null);
                        const { count } = applyServerErrorsToForm(fieldErrors, form.setError);
                        if (count > 0) {
                            toast.error(
                                `${count} ${count === 1 ? 'field needs' : 'fields need'} attention.`,
                            );
                        }
                        return;
                    }
                    if (resp.status === 409) {
                        setConflict(true);
                        return;
                    }
                    if (!resp.ok) {
                        toast.error(body.message || `Save failed (${resp.status}).`);
                        return;
                    }
                    form.reset(values);
                    toast.success(body.message || 'Changes saved.');
                    succeeded = true;
                    onSaved();
                } catch {
                    toast.error('Network error while saving the term.');
                } finally {
                    setSaving(false);
                }
            },
            (errors) => {
                const count = Object.keys(errors.data ?? {}).length + (errors.slug ? 1 : 0);
                toast.error(
                    `${Math.max(1, count)} ${count > 1 ? 'fields need' : 'field needs'} attention.`,
                );
            },
        )();

        return succeeded;
    }, [allFields, form, onSaved, payload, saving]);

    React.useEffect(() => {
        updateLayer(layerId, { isDirty, dirtyCount, onRequestSave: submitSave });
    }, [dirtyCount, isDirty, layerId, submitSave, updateLayer]);

    const saveAndClose = async () => {
        if (await submitSave()) forcePopLayer(layerId);
    };

    useSaveScope({
        scopeId: layerId,
        priority: 10 + depth,
        isDirty,
        isSaving: saving,
        enabled: Boolean(payload?.canManage),
        onSave: saveAndClose,
    });

    const fieldContext = useSlideoutFieldContext({
        site: payload?.term.site ?? 'default',
        collectionTitle: taxonomyTitle,
        routePattern: payload?.taxonomy.route,
        parentTitle: payload?.term.title ?? taxonomyTitle,
        hydratedRelations: payload?.hydratedRelations,
    });

    if (loading) {
        return (
            <div
                role="status"
                className="flex flex-1 items-center justify-center gap-2 py-16 text-sm text-ink-muted"
            >
                <Loader2 className="h-4 w-4 animate-spin text-signal-strong" aria-hidden="true" />
                <span>Loading term…</span>
            </div>
        );
    }

    if (loadError || !payload) {
        return (
            <div className="flex flex-1 flex-col items-center justify-center gap-3 px-6 py-16 text-center">
                <p role="alert" className="text-sm font-medium text-danger">
                    {loadError ?? 'Unable to load the term.'}
                </p>
                <div className="flex gap-2">
                    <Button
                        type="button"
                        variant="secondary"
                        size="sm"
                        onClick={() => setReloadKey((k) => k + 1)}
                    >
                        Try again
                    </Button>
                    <Button
                        type="button"
                        variant="ghost"
                        size="sm"
                        onClick={() => forcePopLayer(layerId)}
                    >
                        Close
                    </Button>
                </div>
            </div>
        );
    }

    const { term, taxonomy, canManage } = payload;
    const disabled = !canManage || saving;
    const singular = taxonomy.singularTitle.toLowerCase();
    const idPrefix = `slideout-${layerId}`;
    const hasOtherFields = allFields.some(
        (f) => !(PROMOTED_HANDLES as readonly string[]).includes(f.handle),
    );

    return (
        <>
            <div className="flex-1 space-y-5 overflow-y-auto px-6 py-5">
                {conflict && (
                    <FormErrorBanner>
                        <p>
                            Someone changed this {singular} since you opened it, so your changes
                            weren&apos;t saved. Loading the latest version discards them.
                        </p>
                        <Button
                            type="button"
                            variant="secondary"
                            size="sm"
                            className="mt-2"
                            onClick={() => setReloadKey((k) => k + 1)}
                        >
                            Load the latest version
                        </Button>
                    </FormErrorBanner>
                )}

                {formError && <FormErrorBanner>{formError}</FormErrorBanner>}

                <div className="grid grid-cols-1 gap-5 sm:grid-cols-2">
                    {titleField && (
                        <Controller
                            control={form.control}
                            name={'data.title' as Path<EntryFormValues>}
                            render={({ field }) => (
                                <FieldRenderer
                                    field={titleField}
                                    name="data.title"
                                    id={`${idPrefix}-title`}
                                    value={field.value}
                                    onChange={field.onChange}
                                    onBlur={field.onBlur}
                                    error={getErrorMessageAtPath(form.formState.errors, 'data.title')}
                                    disabled={disabled}
                                    context={fieldContext}
                                />
                            )}
                        />
                    )}
                    <Controller
                        control={form.control}
                        name="slug"
                        render={({ field }) => (
                            <FieldWrapper
                                id={`${idPrefix}-slug`}
                                name="slug"
                                label="Slug"
                                fieldType="slug"
                                error={form.formState.errors.slug?.message}
                                instructions={
                                    term.slugLocked
                                        ? slugLockReason(payload, singular)
                                        : undefined
                                }
                            >
                                <div className="relative">
                                    <Input
                                        id={`${idPrefix}-slug`}
                                        value={field.value}
                                        readOnly={term.slugLocked}
                                        disabled={disabled}
                                        aria-invalid={Boolean(form.formState.errors.slug)}
                                        aria-describedby={
                                            form.formState.errors.slug
                                                ? `${idPrefix}-slug-error`
                                                : term.slugLocked
                                                  ? `${idPrefix}-slug-help`
                                                  : undefined
                                        }
                                        onChange={(e) => field.onChange(e.target.value)}
                                        onBlur={() => {
                                            const normalized = slugifyText(field.value);
                                            if (!term.slugLocked && normalized !== field.value) {
                                                field.onChange(normalized);
                                            }
                                            field.onBlur();
                                        }}
                                        className={cn(
                                            'font-mono text-[13px]',
                                            term.slugLocked && 'bg-subtle pr-9 text-ink-secondary',
                                        )}
                                    />
                                    {term.slugLocked && (
                                        <Lock
                                            className="pointer-events-none absolute right-3 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-ink-muted"
                                            strokeWidth={1.75}
                                            aria-hidden="true"
                                        />
                                    )}
                                </div>
                            </FieldWrapper>
                        )}
                    />
                </div>

                {hasOtherFields && (
                    <BlueprintForm
                        blueprint={payload.blueprint}
                        form={form}
                        context={fieldContext}
                        placement="all"
                        excludeFieldHandles={PROMOTED_HANDLES}
                        idPrefix={idPrefix}
                        disabled={disabled}
                    />
                )}

                <TermUsage
                    payload={payload}
                    onOpenEntry={(entry, opener) =>
                        openEntrySlideout({
                            title: `Edit entry · ${entry.title}`,
                            parentTitle: term.title,
                            collection: entry.collection,
                            entryId: entry.entryId,
                            jsonUrl: entry.editUrl,
                            editUrl: entry.editUrl,
                            openerElement: opener,
                            onSaved: () => onSaved(),
                        })
                    }
                />
            </div>

            <div className="flex shrink-0 flex-wrap items-center gap-3 border-t border-border bg-surface px-6 py-3.5">
                {canManage && (
                    <Button
                        type="button"
                        variant="destructive-ghost"
                        disabled={saving}
                        onClick={(event) =>
                            onRequestDelete(
                                {
                                    slug: term.slug,
                                    title: term.title,
                                    uri: term.uri,
                                    entryCount: term.entryCount,
                                    editUrl: jsonUrl,
                                },
                                layerId,
                                event.currentTarget,
                            )
                        }
                        className="-ml-2 gap-1.5 px-2"
                    >
                        <Trash2 className="h-4 w-4" strokeWidth={1.75} aria-hidden="true" />
                        <span>Delete {singular}…</span>
                    </Button>
                )}
                <div className="ml-auto flex items-center gap-2">
                    {isDirty && (
                        <span className="mr-1 flex items-center gap-1.5 text-xs text-ink-muted tabular-nums">
                            <span className="h-1.5 w-1.5 rounded-full bg-signal" aria-hidden="true" />
                            {pluralize(dirtyCount, 'unsaved change', 'unsaved changes')}
                        </span>
                    )}
                    <Button
                        type="button"
                        variant="secondary"
                        disabled={saving}
                        onClick={() => requestClose(layerId)}
                    >
                        {canManage ? 'Cancel' : 'Close'}
                    </Button>
                    {canManage && (
                        <Button
                            type="button"
                            disabled={saving}
                            onClick={() => void saveAndClose()}
                            className="gap-2"
                        >
                            <span>{saving ? 'Saving…' : 'Save'}</span>
                            <Kbd className="border-on-accent/25 bg-on-accent/15 text-on-accent">
                                ⌘S
                            </Kbd>
                        </Button>
                    )}
                </div>
            </div>
        </>
    );
}

function slugLockReason({ term, usedByGlobals }: TermEditorPayload, singular: string): string {
    const users = [
        ...(term.entryCount > 0 ? [pluralize(term.entryCount, 'entry', 'entries')] : []),
        ...countHolders(usedByGlobals),
    ];
    if (users.length === 0) return `Locked because this ${singular} is in use.`;
    const one = term.entryCount + usedByGlobals.length === 1;
    return `Locked because ${joinWords(users)} ${one ? 'uses' : 'use'} this ${singular}. Changing it would break ${one ? 'that reference' : 'those references'} and the public page.`;
}

function PublicPageLink({ uri }: { uri: string }) {
    // Only same-site paths: `uri` comes from content files.
    if (!uri.startsWith('/') || uri.startsWith('//')) return null;
    return (
        <span className="flex min-w-0 items-center gap-1.5">
            <span className="shrink-0">Public page</span>
            <a
                href={uri}
                target="_blank"
                rel="noreferrer"
                className="inline-flex min-w-0 items-center gap-1 font-mono text-ink underline decoration-signal-strong underline-offset-[3px]"
            >
                <span className="truncate">{uri}</span>
                <ExternalLink className="h-3 w-3 shrink-0" aria-hidden="true" />
                <span className="sr-only">(opens in a new tab)</span>
            </a>
        </span>
    );
}

function TermUsage({
    payload,
    onOpenEntry,
}: {
    payload: TermEditorPayload;
    onOpenEntry: (entry: TermEditorPayload['usedBy'][number], opener: HTMLElement) => void;
}) {
    const { term, usedBy, usedByCollections, usedByGlobals } = payload;
    const holders = usedByGlobals.length > 0 && <HolderUsage holders={usedByGlobals} />;
    if (term.entryCount === 0) {
        return (
            holders || <p className="text-[13px] text-ink-muted">No entries use this term yet.</p>
        );
    }
    const hiddenCount = term.entryCount - usedBy.length;
    // Below the server's cap, entries are missing only because this user can't view them.
    const hiddenByAccess = usedBy.length < MAX_LISTED_ENTRIES;
    return (
        <>
            <section aria-labelledby="term-usage-heading">
                <div className="mb-2 flex flex-wrap items-baseline gap-2">
                    <h3 id="term-usage-heading" className="text-[13px] font-semibold text-ink">
                        Used by {pluralize(term.entryCount, 'entry', 'entries')}
                    </h3>
                    {usedByCollections.length > 0 && (
                        <span className="text-xs text-ink-muted">
                            {usedByCollections.map((c) => `${c.count} in ${c.title}`).join(', ')}
                        </span>
                    )}
                </div>
                <ul className="divide-y divide-border-row overflow-hidden rounded-md border border-border">
                    {usedBy.map((entry) => {
                        const Icon = collectionIcon(entry.collection);
                        return (
                            <li key={entry.entryId}>
                                <button
                                    type="button"
                                    onClick={(event) => onOpenEntry(entry, event.currentTarget)}
                                    className="flex min-h-9 w-full cursor-pointer items-center gap-2.5 px-3 text-left text-[13px] transition-colors hover:bg-subtle focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-border-focus"
                                >
                                    <Icon
                                        className="h-3.5 w-3.5 shrink-0 text-ink-muted"
                                        strokeWidth={1.75}
                                        aria-hidden="true"
                                    />
                                    <span className="min-w-0 flex-1 py-1.5">
                                        <span className="block truncate font-medium text-ink">
                                            {entry.title}
                                        </span>
                                        {entry.inheritedFrom && (
                                            <span className="block truncate text-xs text-ink-muted">
                                                Inherited from {entry.inheritedFrom.title}
                                            </span>
                                        )}
                                    </span>
                                    <span className="hidden w-20 shrink-0 truncate text-xs text-ink-muted sm:inline">
                                        {entry.collectionTitle}
                                    </span>
                                    <span className="flex w-[92px] shrink-0">
                                        <StatusChip status={entry.status} size="sm" />
                                    </span>
                                    <ChevronRight
                                        className="h-3.5 w-3.5 shrink-0 text-ink-muted"
                                        aria-hidden="true"
                                    />
                                </button>
                            </li>
                        );
                    })}
                    {hiddenCount > 0 && (
                        <li className="bg-canvas px-3 py-2 pl-[34px] text-[13px] text-ink-secondary">
                            {usedBy.length > 0 && 'and '}
                            {pluralize(
                                hiddenCount,
                                usedBy.length > 0 ? 'more entry' : 'entry',
                                usedBy.length > 0 ? 'more entries' : 'entries',
                            )}
                            {hiddenByAccess && ' you can’t view'}
                        </li>
                    )}
                </ul>
            </section>
            {holders}
        </>
    );
}

function HolderUsage({ holders }: { holders: TermHolder[] }) {
    return (
        <section aria-labelledby="term-holder-usage-heading">
            <h3
                id="term-holder-usage-heading"
                className="mb-2 text-[13px] font-semibold text-ink"
            >
                Used by {joinWords(countHolders(holders))}
            </h3>
            <ul className="divide-y divide-border-row overflow-hidden rounded-md border border-border">
                {holders.map((holder) => (
                    <li key={holderKey(holder)}>
                        <Link
                            href={holder.editUrl}
                            className="flex min-h-9 items-center gap-2.5 px-3 text-[13px] font-medium text-ink transition-colors hover:bg-subtle focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-border-focus"
                        >
                            <HolderIcon kind={holder.kind} />
                            <span className="min-w-0 flex-1 truncate">
                                {holderLabel(holder, holders)}
                            </span>
                            <ChevronRight
                                className="h-3.5 w-3.5 shrink-0 text-ink-muted"
                                aria-hidden="true"
                            />
                        </Link>
                    </li>
                ))}
            </ul>
        </section>
    );
}
