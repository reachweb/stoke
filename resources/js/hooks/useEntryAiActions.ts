/**
 * Entry Editor built-in AI actions hook (`R8.1` Wave 6) extracted from `Entries/Edit.tsx`
 * for SRP cohesion and safe lifecycle cancellation across entry/site navigations.
 */

import * as React from 'react';
import { router } from '@inertiajs/react';
import type { Path, UseFormReturn } from 'react-hook-form';
import { toast } from 'sonner';
import type { AiEntryMutationEvent } from '@/hooks/useAiStudioSession';
import { buildJsonHeaders, cpFetch } from '@/lib/csrf';
import type {
    EditorialReadinessDto,
    EntryClassificationResponse,
    SeoGenerationResponse,
    SuggestedTaxonomyTermDto,
    TaxonomyTermSuggestionsDto,
} from '@/types/ai';
import type {
    EntryFormValues,
    EntryLocale,
    ResolvedFieldDef,
    TermSummary,
} from '@/types/blueprint';

export interface UseEntryAiActionsOptions {
    cpPrefix: string;
    collectionHandle: string;
    collectionIndexUrl: string;
    entryId?: string | null;
    entrySite: string;
    entrySlug: string;
    canWrite: boolean;
    isDirty: boolean;
    aiTextReady: boolean;
    aiClassifyReady: boolean;
    allFields: readonly ResolvedFieldDef[];
    locales: readonly EntryLocale[];
    nonLocalizableHandles: ReadonlySet<string>;
    watchedData: Record<string, unknown>;
    form: UseFormReturn<EntryFormValues>;
    isOwnSaveVisitRef: React.MutableRefObject<boolean>;
    bypassLeaveGuardRef: React.MutableRefObject<boolean>;
    reloadEntryWorkflowProps: () => void;
    setTermsByRef: React.Dispatch<React.SetStateAction<Record<string, TermSummary>>>;
}

/**
 * Resolves a top-level or nested `seo` group field path (`data.<handle>` or `data.seo.<subHandle>`)
 * matching `candidates` (and optional `groupCandidates` for nested `seo` subfields) while
 * respecting `nonLocalizableHandles`.
 */
function resolveSeoFieldPath(
    allFields: readonly ResolvedFieldDef[],
    candidates: readonly string[],
    nonLocalizableHandles: ReadonlySet<string>,
    groupCandidates: readonly string[] = candidates,
): Path<EntryFormValues> | null {
    for (const candidate of candidates) {
        if (nonLocalizableHandles.has(candidate)) continue;
        if (allFields.some((f) => f.type !== 'group' && f.handle === candidate)) {
            return `data.${candidate}` as Path<EntryFormValues>;
        }
    }
    const seoGroup = allFields.find(
        (f) => f.handle === 'seo' && f.type === 'group' && !nonLocalizableHandles.has('seo'),
    );
    if (seoGroup && Array.isArray(seoGroup.fields)) {
        for (const candidate of groupCandidates) {
            if (nonLocalizableHandles.has(`seo.${candidate}`)) continue;
            if (seoGroup.fields.some((sub) => sub.type !== 'group' && sub.handle === candidate)) {
                return `data.seo.${candidate}` as Path<EntryFormValues>;
            }
        }
    }
    return null;
}

export function useEntryAiActions({
    cpPrefix,
    collectionHandle,
    collectionIndexUrl,
    entryId,
    entrySite,
    entrySlug,
    canWrite,
    isDirty,
    aiTextReady,
    aiClassifyReady,
    allFields,
    locales,
    nonLocalizableHandles,
    watchedData,
    form,
    isOwnSaveVisitRef,
    bypassLeaveGuardRef,
    reloadEntryWorkflowProps,
    setTermsByRef,
}: UseEntryAiActionsOptions) {
    const [fillingSeo, setFillingSeo] = React.useState(false);
    const [draftingMissingLocales, setDraftingMissingLocales] = React.useState(false);
    const [checkingReadiness, setCheckingReadiness] = React.useState(false);
    const [readinessData, setReadinessData] = React.useState<EditorialReadinessDto | null>(null);
    const [taxonomySuggestions, setTaxonomySuggestions] = React.useState<
        TaxonomyTermSuggestionsDto[]
    >([]);
    const [readinessError, setReadinessError] = React.useState<string | null>(null);
    const [externalAiUpdateBanner, setExternalAiUpdateBanner] = React.useState(false);

    const entryKey = `${collectionHandle}:${entryId ?? 'new'}:${entrySite}`;
    const activeEntryKeyRef = React.useRef(entryKey);
    const seoAbortRef = React.useRef<AbortController | null>(null);
    const readinessAbortRef = React.useRef<AbortController | null>(null);
    const translateAbortRef = React.useRef<AbortController | null>(null);

    // Abort in-flight AI requests and clear entry-scoped readiness/banner state on navigation.
    React.useEffect(() => {
        activeEntryKeyRef.current = entryKey;
        seoAbortRef.current?.abort();
        seoAbortRef.current = null;
        readinessAbortRef.current?.abort();
        readinessAbortRef.current = null;
        translateAbortRef.current?.abort();
        translateAbortRef.current = null;
        setFillingSeo(false);
        setCheckingReadiness(false);
        setDraftingMissingLocales(false);
        setReadinessData(null);
        setTaxonomySuggestions([]);
        setReadinessError(null);
        setExternalAiUpdateBanner(false);
    }, [entryKey]);

    React.useEffect(() => {
        return () => {
            seoAbortRef.current?.abort();
            readinessAbortRef.current?.abort();
            translateAbortRef.current?.abort();
        };
    }, []);

    const handleFillSeoMetadata = React.useCallback(async () => {
        if (!aiTextReady || !canWrite || !entryId || fillingSeo) return;
        const requestKey = activeEntryKeyRef.current;
        seoAbortRef.current?.abort();
        const controller = new AbortController();
        seoAbortRef.current = controller;
        setFillingSeo(true);

        if (isDirty) {
            toast('Analyzed last saved version — save first to include unsaved edits.');
        }

        try {
            const resp = await cpFetch(
                `${cpPrefix}/api/ai/entries/${encodeURIComponent(collectionHandle)}/${encodeURIComponent(entryId)}/seo`,
                {
                    method: 'POST',
                    credentials: 'same-origin',
                    headers: buildJsonHeaders(),
                    signal: controller.signal,
                    body: JSON.stringify({}),
                },
                { cpPrefix },
            );
            if (activeEntryKeyRef.current !== requestKey) return;

            const body = (await resp.json().catch(() => ({}))) as Partial<SeoGenerationResponse>;
            if (!resp.ok || !body.ok || !body.meta) {
                toast.error(body.message || `Could not generate SEO metadata (${resp.status}).`);
                return;
            }

            const titlePath = resolveSeoFieldPath(
                allFields,
                ['seo_meta_title', 'meta_title', 'seo_title'],
                nonLocalizableHandles,
                ['seo_meta_title', 'meta_title', 'seo_title', 'title'],
            );
            const descPath = resolveSeoFieldPath(
                allFields,
                ['seo_meta_description', 'meta_description', 'seo_description'],
                nonLocalizableHandles,
                ['seo_meta_description', 'meta_description', 'seo_description', 'description'],
            );
            const excerptPath = resolveSeoFieldPath(
                allFields,
                ['excerpt', 'summary'],
                nonLocalizableHandles,
            );

            let appliedCount = 0;
            if (titlePath && body.meta.seo_title) {
                form.setValue(titlePath, body.meta.seo_title as never, { shouldDirty: true });
                appliedCount += 1;
            }
            if (descPath && body.meta.seo_description) {
                form.setValue(descPath, body.meta.seo_description as never, { shouldDirty: true });
                appliedCount += 1;
            }
            if (excerptPath && body.meta.excerpt) {
                const existing = form.getValues(excerptPath);
                if (typeof existing !== 'string' || !existing.trim()) {
                    form.setValue(excerptPath, body.meta.excerpt as never, { shouldDirty: true });
                    appliedCount += 1;
                }
            }

            if (appliedCount === 0) {
                toast.warning(
                    'Generated SEO metadata, but no editable SEO fields matched this Blueprint.',
                );
            } else {
                toast.success('Filled SEO metadata. Review and save when ready.');
            }
        } catch (err) {
            if (err instanceof DOMException && err.name === 'AbortError') return;
            if (activeEntryKeyRef.current === requestKey) {
                toast.error('Network error while generating SEO metadata.');
            }
        } finally {
            if (seoAbortRef.current === controller) {
                seoAbortRef.current = null;
                setFillingSeo(false);
            }
        }
    }, [
        aiTextReady,
        allFields,
        canWrite,
        collectionHandle,
        cpPrefix,
        entryId,
        fillingSeo,
        form,
        isDirty,
        nonLocalizableHandles,
    ]);

    const handleCheckEditorialReadiness = React.useCallback(async () => {
        if (!aiClassifyReady || !entryId || checkingReadiness) return;
        const requestKey = activeEntryKeyRef.current;
        readinessAbortRef.current?.abort();
        const controller = new AbortController();
        readinessAbortRef.current = controller;
        setCheckingReadiness(true);
        setReadinessError(null);

        if (isDirty) {
            toast('Checking last saved version — save first to score unsaved edits.');
        }

        try {
            const resp = await cpFetch(
                `${cpPrefix}/api/ai/entries/${encodeURIComponent(collectionHandle)}/${encodeURIComponent(entryId)}/classify`,
                {
                    method: 'POST',
                    credentials: 'same-origin',
                    headers: buildJsonHeaders(),
                    signal: controller.signal,
                    body: JSON.stringify({
                        includeReadiness: true,
                        includeTaxonomies: true,
                        multiTag: true,
                    }),
                },
                { cpPrefix },
            );
            if (activeEntryKeyRef.current !== requestKey) return;

            const body = (await resp.json().catch(() => ({}))) as Partial<EntryClassificationResponse>;
            if (!resp.ok || !body.ok) {
                const msg = body.message || `Editorial readiness check failed (${resp.status}).`;
                setReadinessError(msg);
                toast.error(msg);
                return;
            }
            setReadinessData(body.readiness ?? null);
            setTaxonomySuggestions(body.taxonomies ?? []);
        } catch (err) {
            if (err instanceof DOMException && err.name === 'AbortError') return;
            if (activeEntryKeyRef.current === requestKey) {
                const msg = 'Network error while checking editorial readiness.';
                setReadinessError(msg);
                toast.error(msg);
            }
        } finally {
            if (readinessAbortRef.current === controller) {
                readinessAbortRef.current = null;
                setCheckingReadiness(false);
            }
        }
    }, [aiClassifyReady, checkingReadiness, collectionHandle, cpPrefix, entryId, isDirty]);

    const handleDraftMissingLocales = React.useCallback(async () => {
        if (!aiTextReady || !canWrite || !entryId || draftingMissingLocales) return;
        const missing = locales.filter((loc) => !loc.entryId);
        if (missing.length === 0) return;

        const requestKey = activeEntryKeyRef.current;
        translateAbortRef.current?.abort();
        const controller = new AbortController();
        translateAbortRef.current = controller;
        setDraftingMissingLocales(true);

        if (isDirty) {
            toast('Translating last saved version — save first to include unsaved edits.');
        }

        let queued = 0;
        let failed = 0;
        let lastErrorMessage: string | null = null;
        try {
            for (const loc of missing) {
                if (activeEntryKeyRef.current !== requestKey) return;
                const resp = await cpFetch(
                    `${cpPrefix}/api/ai/entries/${encodeURIComponent(collectionHandle)}/${encodeURIComponent(entryId)}/translate/${encodeURIComponent(loc.site)}`,
                    {
                        method: 'POST',
                        credentials: 'same-origin',
                        headers: buildJsonHeaders(),
                        signal: controller.signal,
                        body: JSON.stringify({ overwrite: false }),
                    },
                    { cpPrefix },
                );
                if (resp.ok) {
                    queued += 1;
                } else {
                    failed += 1;
                    const errBody = (await resp.json().catch(() => ({}))) as { message?: string };
                    if (errBody.message) {
                        lastErrorMessage = errBody.message;
                    }
                }
            }
            if (activeEntryKeyRef.current !== requestKey) return;

            if (queued > 0) {
                if (failed > 0) {
                    toast.warning(
                        `Queued ${queued} AI ${queued === 1 ? 'translation' : 'translations'}, but ${failed} failed${lastErrorMessage ? `: ${lastErrorMessage}` : '.'}`,
                    );
                } else {
                    toast.success(
                        `Queued ${queued} AI ${queued === 1 ? 'translation' : 'translations'} in AI / MCP Inbox.`,
                    );
                }
                isOwnSaveVisitRef.current = true;
                router.reload({
                    only: ['locales', 'aiPendingCount'],
                    onFinish: () => {
                        isOwnSaveVisitRef.current = false;
                    },
                });
            } else if (failed > 0) {
                toast.error(lastErrorMessage || 'Could not start AI translation workflow.');
            }
        } catch (err) {
            if (err instanceof DOMException && err.name === 'AbortError') return;
            if (activeEntryKeyRef.current === requestKey) {
                toast.error('Network error while starting AI translation workflow.');
            }
        } finally {
            if (translateAbortRef.current === controller) {
                translateAbortRef.current = null;
                setDraftingMissingLocales(false);
            }
        }
    }, [
        aiTextReady,
        canWrite,
        collectionHandle,
        cpPrefix,
        draftingMissingLocales,
        entryId,
        isDirty,
        isOwnSaveVisitRef,
        locales,
    ]);

    const assignedTermValues = React.useMemo(() => {
        const set = new Set<string>();
        for (const f of allFields) {
            if (f.type !== 'terms') continue;
            const single =
                typeof f.config?.taxonomy === 'string' && f.config.taxonomy.trim()
                    ? f.config.taxonomy.trim().toLowerCase()
                    : null;
            const multi = Array.isArray(f.config?.taxonomies)
                ? f.config.taxonomies
                      .filter((t): t is string => typeof t === 'string' && Boolean(t.trim()))
                      .map((t) => t.trim().toLowerCase())
                : [];
            const fieldTaxonomies = Array.from(
                new Set(
                    single
                        ? [single, ...multi]
                        : multi.length > 0
                          ? multi
                          : [f.handle.toLowerCase()],
                ),
            );

            const rawValues: string[] = [];
            const val = watchedData[f.handle];
            if (typeof val === 'string' && val.trim()) {
                rawValues.push(val.trim().toLowerCase());
            } else if (Array.isArray(val)) {
                for (const item of val) {
                    if (typeof item === 'string' && item.trim()) {
                        rawValues.push(item.trim().toLowerCase());
                    }
                }
            }

            for (const raw of rawValues) {
                if (raw.includes('::')) {
                    set.add(raw);
                    const [tax, ...rest] = raw.split('::');
                    const slug = rest.join('::');
                    if (tax && slug) {
                        set.add(`${tax}:${slug}`);
                    }
                } else if (raw.includes(':')) {
                    set.add(raw);
                } else {
                    for (const tax of fieldTaxonomies) {
                        set.add(`${tax}:${raw}`);
                    }
                }
            }
        }
        return set;
    }, [allFields, watchedData]);

    const handleAddSuggestedTerm = React.useCallback(
        (taxonomyHandle: string, term: SuggestedTaxonomyTermDto) => {
            if (!canWrite) return;

            // Match strictly to a `terms` field wired to `taxonomyHandle` (or an unconstrained
            // `terms` field matching the handle) — never insert into an unrelated taxonomy field.
            const matchingField = allFields.find((f) => {
                if (f.type !== 'terms') return false;
                const single = typeof f.config?.taxonomy === 'string' ? f.config.taxonomy : null;
                const multi = Array.isArray(f.config?.taxonomies) ? f.config.taxonomies : [];
                const hasExplicitConstraint = Boolean(single) || multi.length > 0;
                if (single === taxonomyHandle || multi.includes(taxonomyHandle)) {
                    return true;
                }
                return !hasExplicitConstraint && f.handle === taxonomyHandle;
            });

            if (!matchingField) {
                toast.error(`No taxonomy field found for "${taxonomyHandle}".`);
                return;
            }
            if (nonLocalizableHandles.has(matchingField.handle)) {
                toast.error(
                    `"${matchingField.display}" is inherited from the origin locale and cannot be edited here.`,
                );
                return;
            }

            const path = `data.${matchingField.handle}` as Path<EntryFormValues>;
            const currentVal = form.getValues(path);
            const isSingleSelect = matchingField.isMultiple === false;

            if (isSingleSelect) {
                const currentStr = typeof currentVal === 'string' ? currentVal.trim() : '';
                if (
                    currentStr.toLowerCase() === term.slug.toLowerCase() ||
                    currentStr.toLowerCase() === term.termId.toLowerCase()
                ) {
                    return;
                }
                form.setValue(path, term.slug as never, { shouldDirty: true });
            } else {
                const nextList = Array.isArray(currentVal)
                    ? currentVal.map(String)
                    : typeof currentVal === 'string' && currentVal.trim()
                      ? [currentVal.trim()]
                      : [];
                if (
                    nextList.some(
                        (existing) =>
                            existing.toLowerCase() === term.slug.toLowerCase() ||
                            existing.toLowerCase() === term.termId.toLowerCase(),
                    )
                ) {
                    return;
                }
                nextList.push(term.slug);
                form.setValue(path, nextList as never, { shouldDirty: true });
            }

            setTermsByRef((prev) => ({
                ...prev,
                [term.slug]: {
                    id: term.termId,
                    slug: term.slug,
                    title: term.title,
                    taxonomy: taxonomyHandle,
                    taxonomyTitle: taxonomyHandle,
                    entryCount: prev[term.slug]?.entryCount ?? 0,
                },
            }));
            toast.success(`Added "${term.title}" to ${matchingField.display}.`);
        },
        [allFields, canWrite, form, nonLocalizableHandles, setTermsByRef],
    );

    const handleAiEntryMutated = React.useCallback(
        (mutations: AiEntryMutationEvent[]) => {
            const matchesCurrent = (m: AiEntryMutationEvent) => {
                if (m.targetId) {
                    return Boolean(entryId && m.targetId === entryId);
                }
                if (m.targetCollection && m.targetSlug) {
                    const siteMatches = !m.targetSite || m.targetSite === entrySite;
                    return (
                        m.targetCollection === collectionHandle &&
                        m.targetSlug === entrySlug &&
                        siteMatches
                    );
                }
                // Fallback when tool result lacked explicit target args.
                return true;
            };

            const relevant = mutations.filter(matchesCurrent);
            if (relevant.length === 0) return;

            if (relevant.some((m) => m.tool === 'delete_entry')) {
                toast('AI Studio deleted this entry. Returning to collection…');
                bypassLeaveGuardRef.current = true;
                router.visit(collectionIndexUrl, {
                    onFinish: () => {
                        bypassLeaveGuardRef.current = false;
                    },
                });
                return;
            }

            if (form.formState.isDirty) {
                // Protect unsaved user edits from being wiped by `form.reset()` on etag change.
                setExternalAiUpdateBanner(true);
                toast.warning(
                    'AI Studio updated this entry on disk. Reload from the banner when ready to review.',
                );
                return;
            }

            reloadEntryWorkflowProps();
        },
        [
            bypassLeaveGuardRef,
            collectionHandle,
            collectionIndexUrl,
            entryId,
            entrySite,
            entrySlug,
            form.formState.isDirty,
            reloadEntryWorkflowProps,
        ],
    );

    return {
        fillingSeo,
        draftingMissingLocales,
        checkingReadiness,
        readinessData,
        taxonomySuggestions,
        readinessError,
        externalAiUpdateBanner,
        dismissExternalAiUpdateBanner: () => setExternalAiUpdateBanner(false),
        assignedTermValues,
        handleFillSeoMetadata,
        handleCheckEditorialReadiness,
        handleDraftMissingLocales,
        handleAddSuggestedTerm,
        handleAiEntryMutated,
    };
}
