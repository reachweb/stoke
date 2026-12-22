import * as React from 'react';
import { Link } from '@inertiajs/react';
import { ArrowRight, Lock, Trash2 } from 'lucide-react';
import { toast } from 'sonner';
import { useSlideoutStack } from '@/components/studio/SlideoutStackContext';
import {
    CollectionPicker,
    countHolders,
    defaultTaxonomyRoute,
    fieldPhrase,
    FormErrorBanner,
    holderLabel,
    InlineFieldError,
    joinWords,
    placeFormErrors,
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
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Kbd } from '@/components/ui/kbd';
import { Label } from '@/components/ui/label';
import { useSaveScope, useSuspendSaveShortcut } from '@/hooks/useHotkeys';
import { useReturnFocus } from '@/hooks/useReturnFocus';
import { buildJsonHeaders, cpFetch } from '@/lib/csrf';
import { normalizeValidationErrors } from '@/lib/precognition';
import type {
    TaxonomyCollectionOption,
    TaxonomyDeleteBlockers,
    TaxonomyMeta,
} from '@/types/blueprint';

export interface TaxonomySettingsBodyProps {
    layerId: string;
    depth: number;
    taxonomy: TaxonomyMeta;
    collectionOptions: TaxonomyCollectionOption[];
    cpPrefix: string;
    onSaved: () => void;
    onDeleted: () => void;
    /** Reloads the page after a conflict, once this slideout is closed. */
    onReload: () => void;
}

function sameHandles(a: string[], b: string[]): boolean {
    return a.length === b.length && a.every((handle) => b.includes(handle));
}

function deleteBlockedReason({ entryCount, globals, fields }: TaxonomyDeleteBlockers): string {
    const reasons: Array<{ why: string; fix: string }> = [];
    if (entryCount > 0) {
        reasons.push({
            why: `${pluralize(entryCount, 'entry uses', 'entries use')} its terms`,
            fix: `the terms from ${entryCount === 1 ? 'that entry' : 'those entries'}`,
        });
    }
    if (globals.length > 0) {
        const names = globals.map((holder) => holderLabel(holder, globals)).join(', ');
        reasons.push({
            why: `${joinWords(countHolders(globals))} ${globals.length === 1 ? 'uses' : 'use'} its terms (${names})`,
            fix: 'the terms from there',
        });
    }
    if (fields.length > 0) {
        const names = fields.map((f) => `${f.fieldHandle} in ${f.blueprintKey}`).join(', ');
        reasons.push({
            why: `${fields.length === 1 ? 'a Blueprint field uses' : `${fields.length} Blueprint fields use`} it (${names})`,
            fix: fields.length === 1 ? 'that field' : 'those fields',
        });
    }
    if (reasons.length === 0) return 'Unavailable while this taxonomy is in use.';
    const fix = reasons.length === 1 ? reasons[0].fix : reasons.length === 2 ? 'both' : 'all three';
    return `Unavailable while ${joinWords(reasons.map((r) => r.why))}. Remove ${fix} first.`;
}

/** Taxonomy settings inside the shared slideout stack (`frame:wzkjnvanfy`). */
export function TaxonomySettingsBody({
    layerId,
    depth,
    taxonomy,
    collectionOptions,
    cpPrefix,
    onSaved,
    onDeleted,
    onReload,
}: TaxonomySettingsBodyProps) {
    const { updateLayer, requestClose, forcePopLayer } = useSlideoutStack();
    const [title, setTitle] = React.useState(taxonomy.title);
    const [route, setRoute] = React.useState(taxonomy.route ?? '');
    const [collections, setCollections] = React.useState<string[]>(taxonomy.linkedCollections);
    // Empty when the user may not link collections; the save then leaves the links alone.
    const canLinkCollections = collectionOptions.length > 0;
    const [errors, setErrors] = React.useState<Record<string, string>>({});
    const [conflict, setConflict] = React.useState(false);
    const [saving, setSaving] = React.useState(false);
    const [confirmOpen, setConfirmOpen] = React.useState(false);
    const [deleting, setDeleting] = React.useState(false);
    const [blockers, setBlockers] = React.useState(taxonomy.deleteBlockers);
    const [deletable, setDeletable] = React.useState(taxonomy.deletable);

    const dirtyCount =
        (title !== taxonomy.title ? 1 : 0) +
        (route.trim() !== (taxonomy.route ?? '') ? 1 : 0) +
        (sameHandles(collections, taxonomy.linkedCollections) ? 0 : 1);
    const isDirty = dirtyCount > 0;
    const singular = taxonomy.singularTitle.toLowerCase();
    const idPrefix = `taxonomy-settings-${taxonomy.handle}`;

    const clearError = (field: string) =>
        setErrors((prev) => {
            if (!(field in prev)) return prev;
            const next = { ...prev };
            delete next[field];
            return next;
        });

    const submitSave = React.useCallback(async (): Promise<boolean> => {
        if (saving) return false;
        if (!title.trim()) {
            setErrors({ title: 'Title is required.' });
            return false;
        }
        setSaving(true);
        setErrors({});
        try {
            const resp = await cpFetch(
                taxonomy.updateUrl,
                {
                    method: 'PUT',
                    credentials: 'same-origin',
                    headers: buildJsonHeaders(),
                    body: JSON.stringify({
                        title: title.trim(),
                        route: route.trim() || null,
                        ...(canLinkCollections && { collections }),
                        etag: taxonomy.etag,
                    }),
                },
                { cpPrefix },
            );
            const body = (await resp.json().catch(() => ({}))) as {
                message?: string;
                errors?: Record<string, unknown>;
            };
            if (resp.status === 409) {
                setConflict(true);
                return false;
            }
            if (!resp.ok) {
                setErrors(
                    placeFormErrors(
                        normalizeValidationErrors(body.errors),
                        ['title', 'route', ...(canLinkCollections ? ['collections'] : [])],
                        body.message || `Save failed (${resp.status}).`,
                    ),
                );
                return false;
            }
            toast.success(body.message || 'Settings saved.');
            onSaved();
            return true;
        } catch {
            setErrors({ form: 'Network error while saving. Try again.' });
            return false;
        } finally {
            setSaving(false);
        }
    }, [canLinkCollections, collections, cpPrefix, onSaved, route, saving, taxonomy.etag, taxonomy.updateUrl, title]);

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
        onSave: saveAndClose,
    });
    useSuspendSaveShortcut(confirmOpen);
    const { setOpener, onCloseAutoFocus } = useReturnFocus();

    const handleDelete = async () => {
        if (deleting) return;
        setDeleting(true);
        try {
            const resp = await cpFetch(
                taxonomy.updateUrl,
                { method: 'DELETE', credentials: 'same-origin', headers: buildJsonHeaders() },
                { cpPrefix },
            );
            const body = (await resp.json().catch(() => ({}))) as {
                message?: string;
                deleteBlockers?: TaxonomyDeleteBlockers;
            };
            if (!resp.ok) {
                if (resp.status === 409 && body.deleteBlockers) {
                    setBlockers(body.deleteBlockers);
                    setDeletable(false);
                }
                setConfirmOpen(false);
                toast.error(body.message || `Delete failed (${resp.status}).`);
                return;
            }
            toast.success(body.message || `Deleted ${taxonomy.title}.`);
            forcePopLayer(layerId);
            onDeleted();
        } catch {
            toast.error('Network error while deleting the taxonomy.');
        } finally {
            setDeleting(false);
        }
    };

    return (
        <>
            <form
                noValidate
                onSubmit={(event) => {
                    event.preventDefault();
                    void saveAndClose();
                }}
                className="flex min-h-0 flex-1 flex-col"
            >
                <div className="flex-1 space-y-6 overflow-y-auto px-6 py-6">
                    {conflict && (
                        <FormErrorBanner>
                            <p>
                                These settings changed since you opened them, so yours weren&apos;t
                                saved. Loading the latest version discards your changes.
                            </p>
                            <Button
                                type="button"
                                variant="secondary"
                                size="sm"
                                className="mt-2"
                                onClick={() => {
                                    forcePopLayer(layerId);
                                    onReload();
                                }}
                            >
                                Load the latest version
                            </Button>
                        </FormErrorBanner>
                    )}
                    {errors.form && <FormErrorBanner>{errors.form}</FormErrorBanner>}

                    <div className="grid grid-cols-1 gap-5 sm:grid-cols-2">
                        <div className="space-y-1.5">
                            <Label htmlFor={`${idPrefix}-title`}>Title</Label>
                            <Input
                                id={`${idPrefix}-title`}
                                value={title}
                                onChange={(e) => {
                                    setTitle(e.target.value);
                                    clearError('title');
                                }}
                                disabled={saving}
                                aria-invalid={Boolean(errors.title)}
                                aria-describedby={
                                    errors.title ? `${idPrefix}-title-error` : undefined
                                }
                                required
                            />
                            {errors.title && (
                                <InlineFieldError id={`${idPrefix}-title-error`}>
                                    {errors.title}
                                </InlineFieldError>
                            )}
                        </div>
                        <div className="space-y-1.5">
                            <Label htmlFor={`${idPrefix}-handle`}>Handle</Label>
                            <div className="relative">
                                <Input
                                    id={`${idPrefix}-handle`}
                                    value={taxonomy.handle}
                                    readOnly
                                    aria-describedby={`${idPrefix}-handle-help`}
                                    className="bg-subtle pr-9 font-mono text-[13px] text-ink-secondary"
                                />
                                <Lock
                                    className="pointer-events-none absolute right-3 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-ink-muted"
                                    strokeWidth={1.75}
                                    aria-hidden="true"
                                />
                            </div>
                            <p
                                id={`${idPrefix}-handle-help`}
                                className="text-[12.5px] leading-[18px] text-ink-secondary"
                            >
                                The handle can&apos;t be changed.
                            </p>
                        </div>
                    </div>

                    <div className="space-y-1.5">
                        <div className="flex items-baseline justify-between">
                            <Label htmlFor={`${idPrefix}-route`}>Route pattern</Label>
                            <span className="text-xs text-ink-muted">Optional</span>
                        </div>
                        <Input
                            id={`${idPrefix}-route`}
                            value={route}
                            onChange={(e) => {
                                setRoute(e.target.value);
                                clearError('route');
                            }}
                            placeholder={defaultTaxonomyRoute(taxonomy.handle)}
                            disabled={saving}
                            aria-invalid={Boolean(errors.route)}
                            aria-describedby={`${idPrefix}-route-help`}
                            className="font-mono text-[13px]"
                        />
                        {errors.route ? (
                            <InlineFieldError id={`${idPrefix}-route-help`}>
                                {errors.route}
                            </InlineFieldError>
                        ) : (
                            <p
                                id={`${idPrefix}-route-help`}
                                className="text-[12.5px] leading-[18px] text-ink-secondary"
                            >
                                Leave empty to use {defaultTaxonomyRoute(taxonomy.handle)}.
                            </p>
                        )}
                    </div>

                    {canLinkCollections ? (
                        <CollectionPicker
                            idPrefix={idPrefix}
                            options={collectionOptions}
                            selected={collections}
                            onChange={(next) => {
                                setCollections(next);
                                clearError('collections');
                            }}
                            disabled={saving}
                            error={errors.collections}
                            description={
                                <>
                                    <p>
                                        Choosing a collection adds {fieldPhrase(title)} to its entries.
                                    </p>
                                    <p>
                                        Leaving one out keeps the field and what&apos;s already tagged.
                                    </p>
                                </>
                            }
                        />
                    ) : (
                        taxonomy.linkedCollections.length > 0 && (
                            <div className="space-y-1.5">
                                <h3 className="text-[13px] font-medium text-ink">Used by</h3>
                                <p className="text-[13px] text-ink">
                                    {taxonomy.linkedCollections
                                        .map(
                                            (handle) =>
                                                taxonomy.collections.find(
                                                    (c) => c.handle === handle,
                                                )?.title ?? handle,
                                        )
                                        .join(', ')}
                                </p>
                                <p className="text-[12.5px] leading-[18px] text-ink-secondary">
                                    You don&apos;t have permission to change which collections use
                                    it.
                                </p>
                            </div>
                        )
                    )}

                    <section className="flex flex-wrap items-center justify-between gap-3 border-t border-border pt-6">
                        <div>
                            <h3 className="text-[13px] font-medium text-ink">Term fields</h3>
                            <p className="mt-0.5 text-[12.5px] text-ink-secondary">
                                {taxonomy.blueprintUrl
                                    ? `The fields each ${singular} has are set in its blueprint.`
                                    : `Each ${singular} has only a title until you add a blueprint.`}
                            </p>
                        </div>
                        <Link
                            href={taxonomy.blueprintUrl ?? `${cpPrefix}/blueprints`}
                            className="group inline-flex items-center gap-1.5 text-[13px] font-medium text-ink underline decoration-signal-strong underline-offset-[3px]"
                        >
                            {taxonomy.blueprintUrl
                                ? 'Edit in Blueprint builder'
                                : 'Open Blueprint builder'}
                            <ArrowRight className="h-3.5 w-3.5" aria-hidden="true" />
                        </Link>
                    </section>

                    <section className="flex flex-wrap items-center justify-between gap-3 border-t border-border pt-6">
                        <div className="min-w-0 flex-1">
                            <h3 className="text-[13px] font-medium text-ink">Delete taxonomy</h3>
                            <p
                                id={`${idPrefix}-delete-help`}
                                className="mt-0.5 break-words text-[12.5px] text-ink-secondary"
                            >
                                {deletable
                                    ? `Removes ${taxonomy.title} and all its terms.`
                                    : deleteBlockedReason(blockers)}
                            </p>
                        </div>
                        <Button
                            type="button"
                            variant={deletable ? 'destructive-ghost' : 'outline'}
                            disabled={!deletable || saving}
                            aria-describedby={`${idPrefix}-delete-help`}
                            onClick={(event) => {
                                setOpener(event.currentTarget);
                                setConfirmOpen(true);
                            }}
                            className="gap-1.5"
                        >
                            <Trash2 className="h-4 w-4" strokeWidth={1.75} aria-hidden="true" />
                            <span>Delete</span>
                        </Button>
                    </section>
                </div>

                <div className="flex shrink-0 items-center justify-end gap-2 border-t border-border bg-surface px-6 py-3.5">
                    {isDirty && (
                        <span className="mr-auto flex items-center gap-1.5 text-xs text-ink-muted tabular-nums">
                            <span className="h-1.5 w-1.5 rounded-full bg-signal" aria-hidden="true" />
                            {pluralize(dirtyCount, 'unsaved change', 'unsaved changes')}
                        </span>
                    )}
                    <Button
                        type="button"
                        variant="secondary"
                        disabled={saving}
                        onClick={() => requestClose(layerId)}
                        className="gap-2"
                    >
                        <span>Cancel</span>
                        <Kbd>Esc</Kbd>
                    </Button>
                    <Button type="submit" disabled={saving}>
                        {saving ? 'Saving…' : 'Save'}
                    </Button>
                </div>
            </form>

            <AlertDialog
                open={confirmOpen}
                onOpenChange={(next) => {
                    if (!deleting) setConfirmOpen(next);
                }}
            >
                <AlertDialogContent onCloseAutoFocus={onCloseAutoFocus}>
                    <AlertDialogHeader>
                        <div className="flex items-start gap-3.5">
                            <span
                                className="grid h-9 w-9 shrink-0 place-items-center rounded-md border border-danger-border bg-danger-soft text-danger"
                                aria-hidden="true"
                            >
                                <Trash2 className="h-4 w-4" strokeWidth={1.75} />
                            </span>
                            <div className="min-w-0 flex-1 space-y-1.5">
                                <AlertDialogTitle>Delete “{taxonomy.title}”?</AlertDialogTitle>
                                <AlertDialogDescription>
                                    This removes{' '}
                                    <code className="rounded-sm border border-border bg-subtle px-1.5 py-0.5 font-mono text-xs text-ink">
                                        content/taxonomies/{taxonomy.handle}/
                                    </code>{' '}
                                    with all its terms, and unlinks it from its collections.
                                </AlertDialogDescription>
                            </div>
                        </div>
                    </AlertDialogHeader>
                    <AlertDialogFooter>
                        <AlertDialogCancel disabled={deleting} className="gap-2">
                            <span>Cancel</span>
                            <Kbd>Esc</Kbd>
                        </AlertDialogCancel>
                        <AlertDialogAction
                            variant="destructive"
                            disabled={deleting}
                            onClick={(event) => {
                                event.preventDefault();
                                void handleDelete();
                            }}
                            className="gap-1.5"
                        >
                            <Trash2 className="h-3.5 w-3.5" aria-hidden="true" />
                            <span>{deleting ? 'Deleting…' : 'Delete taxonomy'}</span>
                        </AlertDialogAction>
                    </AlertDialogFooter>
                </AlertDialogContent>
            </AlertDialog>
        </>
    );
}
