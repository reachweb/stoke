import * as React from 'react';
import { Head, Link, router, usePage } from '@inertiajs/react';
import { useForm as useRhfForm } from 'react-hook-form';
import { AlertCircle, ChevronRight, FileCode2, Globe2 } from 'lucide-react';
import { toast } from 'sonner';
import { BlueprintForm } from '@/components/fields/BlueprintForm';
import type { FieldRenderContext } from '@/components/fields/types';
import { SlideoutStackHost } from '@/components/studio/SlideoutDrawer';
import {
    SlideoutStackProvider,
    useSlideoutStack,
} from '@/components/studio/SlideoutStackContext';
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
import { Kbd } from '@/components/ui/kbd';
import { useSaveScope } from '@/hooks/useHotkeys';
import { StudioLayout } from '@/layouts/StudioLayout';
import {
    applyServerErrorsToForm,
    createBlueprintAjvResolver,
    flattenFormErrors,
} from '@/lib/blueprintResolver';
import { buildJsonHeaders, cpFetch } from '@/lib/csrf';
import {
    clearGlobalViewportSnapshot,
    clearGlobalViewportSnapshotIfSame,
    peekGlobalViewportSnapshot,
    saveGlobalViewportSnapshot,
    type GlobalViewportSnapshot,
} from '@/lib/localeSwitchState';
import { cn } from '@/lib/utils';
import type {
    ElementSummary,
    EntryFormValues,
    ResolvedFieldDef,
    TermSummary,
} from '@/types/blueprint';
import type { SharedPageProps } from '@/types/inertia';
import type { AssetItemDto } from '@/types/media';
import type { GlobalsEditPayload } from '@/types/schemaBuilder';

type GlobalsEditPageProps = SharedPageProps & GlobalsEditPayload;

function countDirtyLeaves(obj: unknown): number {
    if (!obj) return 0;
    if (obj === true) return 1;
    if (Array.isArray(obj)) {
        return obj.reduce<number>((sum, item) => sum + countDirtyLeaves(item), 0);
    }
    if (typeof obj === 'object') {
        return Object.values(obj as Record<string, unknown>).reduce<number>(
            (sum, v) => sum + countDirtyLeaves(v),
            0,
        );
    }
    return 0;
}

function buildInitialValues(props: GlobalsEditPayload): EntryFormValues {
    return {
        slug: props.global?.handle ?? '',
        status: 'published',
        publishedAt: null,
        blueprint: props.global?.blueprint ?? '',
        site: props.global?.site ?? 'default',
        originId: null,
        data: { ...(props.global?.data ?? {}) },
        bodyMarkdown: '',
    };
}

function GlobalsEditContent() {
    const props = usePage<GlobalsEditPageProps>().props;
    const { openEntrySlideout } = useSlideoutStack();

    if (props.empty || !props.global || !props.blueprint) {
        return (
            <>
                <Head title="Globals" />
                <StudioLayout activeSection="globals" breadcrumbs={[{ label: 'Globals' }]}>
                    <div className="mx-auto max-w-[680px] px-6 py-16 text-center space-y-3">
                        <div className="mx-auto grid h-12 w-12 place-items-center rounded-xl border border-border bg-subtle text-ink-muted">
                            <Globe2 className="h-5 w-5" strokeWidth={1.75} />
                        </div>
                        <h1 className="text-[20px] font-semibold text-ink">No Global Sets yet</h1>
                        <p className="text-[13.5px] text-ink-secondary">
                            Create a Blueprint in the <code className="font-mono">globals</code>{' '}
                            namespace to configure site-wide settings, branding, or navigation
                            defaults.
                        </p>
                        {props.blueprintsUrl && (
                            <div className="pt-2">
                                <Button asChild size="sm">
                                    <Link href={props.blueprintsUrl}>Open Blueprints</Link>
                                </Button>
                            </div>
                        )}
                    </div>
                </StudioLayout>
            </>
        );
    }

    const globalMeta = props.global;
    const blueprint = props.blueprint;
    const jsonSchema = props.jsonSchema ?? { type: 'object', properties: {} };
    const locales = props.locales ?? [];
    const canEdit = Boolean(props.canEdit);

    const allFields = React.useMemo<ResolvedFieldDef[]>(
        () => blueprint.sections.flatMap((s) => s.fields),
        [blueprint.sections],
    );

    const [etag, setEtag] = React.useState<string | null>(globalMeta.etag ?? null);
    const [saving, setSaving] = React.useState(false);
    const [initialViewport] = React.useState<GlobalViewportSnapshot | null>(() =>
        peekGlobalViewportSnapshot({ handle: globalMeta.handle, site: globalMeta.site }),
    );
    const [activeTab, setActiveTab] = React.useState<string>(() => {
        const savedTab = initialViewport?.activeTab;
        if (savedTab && blueprint.sections.some((section) => section.key === savedTab)) {
            return savedTab;
        }
        return blueprint.sections[0]?.key ?? '';
    });
    const [entriesByRef, setEntriesByRef] = React.useState<Record<string, ElementSummary>>(
        () => props.hydratedRelations?.entries ?? {},
    );
    const [termsByRef, setTermsByRef] = React.useState<Record<string, TermSummary>>(
        () => props.hydratedRelations?.terms ?? {},
    );
    const [assetsByPath, setAssetsByPath] = React.useState<Record<string, AssetItemDto>>(
        () => props.hydratedRelations?.assets ?? {},
    );

    const [pendingNavUrl, setPendingNavUrl] = React.useState<string | null>(null);
    const pendingNavPreserveScrollRef = React.useRef(false);
    const bypassGuardRef = React.useRef(false);

    React.useLayoutEffect(() => {
        if (!initialViewport) {
            clearGlobalViewportSnapshot();
            return undefined;
        }

        const applyScroll = () => {
            const scrollMain = document.querySelector<HTMLElement>('main[scroll-region]');
            if (scrollMain) {
                scrollMain.scrollTop = initialViewport.mainScrollTop;
                scrollMain.scrollLeft = initialViewport.mainScrollLeft;
            }
            if (
                typeof window !== 'undefined' &&
                typeof window.scrollTo === 'function' &&
                (initialViewport.windowScrollX > 0 || initialViewport.windowScrollY > 0)
            ) {
                try {
                    window.scrollTo(
                        initialViewport.windowScrollX,
                        initialViewport.windowScrollY,
                    );
                } catch {
                    // Ignore scrollTo errors in jsdom.
                }
            }
        };

        applyScroll();

        let cancelled = false;
        let raf2: number | null = null;
        const raf1 =
            typeof window !== 'undefined' && typeof window.requestAnimationFrame === 'function'
                ? window.requestAnimationFrame(() => {
                      if (cancelled) return;
                      applyScroll();
                      raf2 = window.requestAnimationFrame(() => {
                          if (cancelled) return;
                          applyScroll();
                          clearGlobalViewportSnapshotIfSame(initialViewport);
                      });
                  })
                : null;

        if (raf1 === null) {
            clearGlobalViewportSnapshotIfSame(initialViewport);
        }

        return () => {
            cancelled = true;
            if (raf1 !== null) window.cancelAnimationFrame(raf1);
            if (raf2 !== null) window.cancelAnimationFrame(raf2);
        };
    }, [initialViewport]);

    const captureGlobalViewport = React.useCallback(
        (targetSite: string) => {
            const scrollMain =
                typeof document !== 'undefined'
                    ? document.querySelector<HTMLElement>('main[scroll-region]')
                    : null;
            saveGlobalViewportSnapshot({
                handle: globalMeta.handle,
                targetSite,
                activeTab,
                mainScrollTop: scrollMain?.scrollTop ?? 0,
                mainScrollLeft: scrollMain?.scrollLeft ?? 0,
                windowScrollX: typeof window !== 'undefined' ? window.scrollX : 0,
                windowScrollY: typeof window !== 'undefined' ? window.scrollY : 0,
            });
        },
        [activeTab, globalMeta.handle],
    );

    React.useEffect(() => {
        setEtag(globalMeta.etag ?? null);
        setEntriesByRef(props.hydratedRelations?.entries ?? {});
        setTermsByRef(props.hydratedRelations?.terms ?? {});
        setAssetsByPath(props.hydratedRelations?.assets ?? {});
    }, [globalMeta.etag, props.hydratedRelations]);

    const resolver = React.useMemo(
        () =>
            createBlueprintAjvResolver<EntryFormValues>(allFields, jsonSchema, {
                validateSlug: false,
            }),
        [allFields, jsonSchema],
    );

    const form = useRhfForm<EntryFormValues>({
        resolver,
        defaultValues: buildInitialValues(props),
        shouldUnregister: false,
        mode: 'onSubmit',
        reValidateMode: 'onChange',
    });

    const sigRef = React.useRef(`${globalMeta.handle}:${globalMeta.site}:${globalMeta.etag ?? ''}`);
    React.useEffect(() => {
        const nextSig = `${globalMeta.handle}:${globalMeta.site}:${globalMeta.etag ?? ''}`;
        if (nextSig !== sigRef.current) {
            sigRef.current = nextSig;
            form.reset(buildInitialValues(props));
        }
    }, [form, globalMeta.etag, globalMeta.handle, globalMeta.site, props]);

    const isDirty = form.formState.isDirty;
    const dirtyCount = React.useMemo(
        () => (isDirty ? Math.max(1, countDirtyLeaves(form.formState.dirtyFields)) : 0),
        [form.formState.dirtyFields, isDirty],
    );
    const flattenedErrors = React.useMemo(
        () => flattenFormErrors(form.formState.errors),
        [form.formState.errors],
    );

    // Dirty navigation guard
    React.useEffect(() => {
        if (!isDirty) return;
        const onBeforeUnload = (e: BeforeUnloadEvent) => {
            e.preventDefault();
            e.returnValue = '';
        };
        window.addEventListener('beforeunload', onBeforeUnload);
        const removeInertia = router.on('before', (event) => {
            if (bypassGuardRef.current) return;
            const nextUrl = event.detail.visit.url.toString();
            event.preventDefault();
            pendingNavPreserveScrollRef.current = Boolean(event.detail.visit.preserveScroll);
            setPendingNavUrl(nextUrl);
        });
        return () => {
            window.removeEventListener('beforeunload', onBeforeUnload);
            removeInertia();
        };
    }, [isDirty]);

    const submitGlobal = React.useCallback(async (): Promise<boolean> => {
        if (!canEdit || saving) return false;
        if (typeof window !== 'undefined') {
            window.dispatchEvent(new CustomEvent('stoke:flush-editors'));
        }

        let succeeded = false;
        await form.handleSubmit(async (validValues) => {
            setSaving(true);
            try {
                const resp = await cpFetch(globalMeta.saveUrl, {
                    method: 'PUT',
                    credentials: 'same-origin',
                    headers: buildJsonHeaders(),
                    body: JSON.stringify({
                        site: globalMeta.site,
                        data: validValues.data,
                        expectedEtag: etag,
                    }),
                });
                const body = (await resp.json().catch(() => ({}))) as {
                    ok?: boolean;
                    etag?: string;
                    message?: string;
                    errors?: Record<string, string | string[]>;
                };

                if (resp.status === 422 && body.errors) {
                    const { count } = applyServerErrorsToForm(body.errors, form.setError);
                    toast.error(`${count} ${count === 1 ? 'field needs' : 'fields need'} attention.`);
                    succeeded = false;
                    return;
                }

                if (!resp.ok) {
                    toast.error(body.message || `Save failed (${resp.status}).`);
                    succeeded = false;
                    return;
                }

                if (body.etag) {
                    setEtag(body.etag);
                }
                form.reset(validValues, { keepErrors: false, keepDirty: false });
                toast.success(body.message || `Saved "${globalMeta.title}".`);
                succeeded = true;
            } catch {
                toast.error('Network error while saving global set.');
                succeeded = false;
            } finally {
                setSaving(false);
            }
        })();

        return succeeded;
    }, [canEdit, etag, form, globalMeta.saveUrl, globalMeta.site, globalMeta.title, saving]);

    useSaveScope({
        scopeId: `global-edit-${globalMeta.handle}`,
        priority: 1,
        isDirty,
        isSaving: saving,
        enabled: canEdit,
        onSave: () => {
            void submitGlobal();
        },
    });

    const handleDiscard = () => {
        form.reset(buildInitialValues(props), { keepErrors: false, keepDirty: false });
        toast('Unsaved changes discarded.');
    };

    const fieldContext = React.useMemo<FieldRenderContext>(
        () => ({
            site: globalMeta.site,
            collectionTitle: globalMeta.title,
            colorPresets: props.colorPresets,
            entriesByRef,
            termsByRef,
            assetsByPath,
            onEntrySummaryUpdated: (summary) => {
                setEntriesByRef((prev) => ({
                    ...prev,
                    [summary.id]: summary,
                    [summary.slug]: summary,
                }));
            },
            onTermSummaryUpdated: (summary) => {
                setTermsByRef((prev) => ({
                    ...prev,
                    [summary.slug]: summary,
                    [summary.id]: summary,
                }));
            },
            onAssetSummaryUpdated: (asset) => {
                setAssetsByPath((prev) => ({
                    ...prev,
                    [asset.path]: asset,
                }));
            },
            onOpenEntrySlideout: (summary) => {
                openEntrySlideout({
                    title: `Edit ${summary.blueprintTitle} · ${summary.title}`,
                    parentTitle: globalMeta.title,
                    collection: summary.collection,
                    entryId: summary.id,
                    jsonUrl: summary.jsonUrl,
                    editUrl: summary.editUrl,
                    onSaved: (updated) => {
                        setEntriesByRef((prev) => ({
                            ...prev,
                            [updated.id]: updated,
                            [updated.slug]: updated,
                        }));
                    },
                });
            },
        }),
        [
            assetsByPath,
            entriesByRef,
            globalMeta.site,
            globalMeta.title,
            openEntrySlideout,
            props.colorPresets,
            termsByRef,
        ],
    );

    return (
        <>
            <Head title={`Globals · ${globalMeta.title}`} />

            <StudioLayout
                activeSection="globals"
                onSwitchSite={(site) => {
                    const matched = locales.find((loc) => loc.site === site.handle);
                    if (matched && !matched.isCurrent) {
                        captureGlobalViewport(matched.site);
                        router.visit(matched.editUrl, { preserveScroll: true });
                    }
                }}
                customTopBar={({ userMenu }) => (
                    <div className="flex h-[52px] w-full flex-1 items-center justify-between gap-3">
                        <div className="flex min-w-0 items-center gap-2 text-[13px]">
                            <span className="text-ink-muted">Globals</span>
                            <ChevronRight className="h-3.5 w-3.5 shrink-0 text-ink-muted" />
                            <span className="truncate font-semibold text-ink">
                                {globalMeta.title}
                            </span>
                            <code className="hidden rounded-xs border border-border bg-subtle px-1.5 py-0.5 font-mono text-[11px] text-ink-muted sm:inline">
                                {globalMeta.sourcePath}
                            </code>
                        </div>

                        <div className="flex items-center gap-2">
                            {isDirty && (
                                <div className="hidden items-center gap-2 sm:flex">
                                    <span className="inline-flex items-center gap-1.5 text-[12px] text-ink-muted">
                                        <span
                                            className="h-1.5 w-1.5 rounded-full bg-signal"
                                            aria-hidden="true"
                                        />
                                        <span className="tabular-nums">
                                            {dirtyCount}{' '}
                                            {dirtyCount === 1
                                                ? 'unsaved change'
                                                : 'unsaved changes'}
                                        </span>
                                    </span>
                                    <Button
                                        type="button"
                                        variant="ghost"
                                        size="sm"
                                        disabled={saving}
                                        onClick={handleDiscard}
                                        className="h-8 px-2.5 text-[12px] text-ink-secondary"
                                    >
                                        Discard
                                    </Button>
                                </div>
                            )}

                            {canEdit && (
                                <Button
                                    type="button"
                                    size="sm"
                                    disabled={saving || !isDirty}
                                    onClick={() => void submitGlobal()}
                                    className="h-8 gap-2 text-[12.5px]"
                                >
                                    <span>{saving ? 'Saving…' : 'Save changes'}</span>
                                    <Kbd className="border-on-accent/25 bg-on-accent/15 text-on-accent">
                                        ⌘S
                                    </Kbd>
                                </Button>
                            )}

                            {userMenu}
                        </div>
                    </div>
                )}
            >
                <div className="mx-auto max-w-[860px] space-y-6 px-6 py-7">
                    {/* Global Header, Switcher & Locales (`frame:g1zk4a6erw`) */}
                    <div className="flex flex-wrap items-start justify-between gap-4">
                        <div className="space-y-1">
                            <div className="flex flex-wrap items-center gap-2">
                                <h1 className="text-[24px] font-semibold tracking-[-0.02em] text-ink">
                                    {globalMeta.title}
                                </h1>
                                {globalMeta.blueprintEditUrl && (
                                    <Link
                                        href={globalMeta.blueprintEditUrl}
                                        className="inline-flex items-center gap-1 rounded-xs border border-border bg-subtle/60 px-2 py-0.5 font-mono text-[11px] text-ink-muted transition-colors hover:border-border-strong hover:text-ink"
                                    >
                                        <FileCode2 className="h-3 w-3" />
                                        <span>Edit blueprint</span>
                                    </Link>
                                )}
                            </div>
                            <p className="text-[13px] text-ink-secondary">
                                Global values available across every MiniJinja template via{' '}
                                <code className="rounded-xs bg-subtle px-1 py-0.5 font-mono text-[12px] text-ink">
                                    globals.{globalMeta.handle}
                                </code>
                                .
                            </p>
                        </div>

                        {/* Locale Switcher Pill */}
                        {locales.length > 1 && (
                            <div
                                role="navigation"
                                aria-label="Global locales"
                                className="inline-flex items-center gap-0.5 rounded-md border border-border bg-subtle/70 p-0.5"
                            >
                                {locales.map((loc) => (
                                    <Link
                                        key={loc.site}
                                        href={loc.editUrl}
                                        preserveScroll
                                        onClick={(event) => {
                                            if (
                                                !loc.isCurrent &&
                                                !event.defaultPrevented &&
                                                event.button === 0 &&
                                                !event.metaKey &&
                                                !event.ctrlKey &&
                                                !event.shiftKey &&
                                                !event.altKey
                                            ) {
                                                captureGlobalViewport(loc.site);
                                            }
                                        }}
                                        className={cn(
                                            'inline-flex h-7 items-center gap-1 rounded-sm px-2.5 text-[12px] font-medium transition-colors',
                                            loc.isCurrent
                                                ? 'bg-surface text-ink shadow-2xs'
                                                : 'text-ink-muted hover:text-ink',
                                        )}
                                    >
                                        <span>{loc.code}</span>
                                        {loc.exists && (
                                            <span
                                                className="h-1.5 w-1.5 rounded-full bg-published"
                                                aria-hidden="true"
                                            />
                                        )}
                                    </Link>
                                ))}
                            </div>
                        )}
                    </div>

                    {/* Global Set Pills when multiple Global sets exist */}
                    {props.globalsNav.length > 1 && (
                        <div className="flex flex-wrap items-center gap-1.5 border-b border-border pb-3">
                            {props.globalsNav.map((item) => {
                                const active = item.handle === globalMeta.handle;
                                return (
                                    <Link
                                        key={item.handle}
                                        href={item.editUrl}
                                        className={cn(
                                            'inline-flex h-8 items-center rounded-sm border px-3 text-[12.5px] font-medium transition-colors',
                                            active
                                                ? 'border-border-accent-soft bg-accent-soft text-ink font-medium'
                                                : 'border-border bg-surface text-ink-secondary hover:bg-subtle hover:text-ink',
                                        )}
                                    >
                                        {item.title}
                                    </Link>
                                );
                            })}
                        </div>
                    )}

                    {/* Validation Error Summary */}
                    {flattenedErrors.length > 0 && (
                        <div
                            role="alert"
                            className="rounded-lg border border-danger-border bg-danger-soft px-4 py-3 text-[12.5px] text-danger space-y-1"
                        >
                            <div className="flex items-center gap-2 font-semibold">
                                <AlertCircle className="h-4 w-4 shrink-0" />
                                <span>
                                    {flattenedErrors.length}{' '}
                                    {flattenedErrors.length === 1
                                        ? 'field requires'
                                        : 'fields require'}{' '}
                                    attention
                                </span>
                            </div>
                            <ul className="list-disc pl-6 space-y-0.5 text-[12px]">
                                {flattenedErrors.map((err) => (
                                    <li key={err.path}>{err.message}</li>
                                ))}
                            </ul>
                        </div>
                    )}

                    {/* BlueprintForm reusing all 18 Stoke fieldtypes (`frame:g1zk4a6erw`) */}
                    <form
                        onSubmit={(e) => {
                            e.preventDefault();
                            void submitGlobal();
                        }}
                        className="rounded-xl border border-border bg-surface shadow-2xs overflow-hidden"
                    >
                        <BlueprintForm
                            blueprint={blueprint}
                            form={form}
                            context={fieldContext}
                            placement="all"
                            activeTab={activeTab}
                            onActiveTabChange={setActiveTab}
                            disabled={!canEdit || saving}
                            idPrefix={`global-${globalMeta.handle}`}
                            className="p-6"
                        />
                    </form>
                </div>

                {/* Unsaved Changes Leave Dialog (`480px`, no blur) */}
                <AlertDialog
                    open={Boolean(pendingNavUrl)}
                    onOpenChange={(open) => {
                        if (!open) {
                            setPendingNavUrl(null);
                            pendingNavPreserveScrollRef.current = false;
                            clearGlobalViewportSnapshot();
                        }
                    }}
                >
                    <AlertDialogContent>
                        <AlertDialogHeader>
                            <AlertDialogTitle>Leave with unsaved changes?</AlertDialogTitle>
                            <AlertDialogDescription>
                                You have unsaved edits in{' '}
                                <strong className="font-medium text-ink">{globalMeta.title}</strong>
                                . Save before navigating away or discard them.
                            </AlertDialogDescription>
                        </AlertDialogHeader>
                        <AlertDialogFooter className="sm:justify-between">
                            <button
                                type="button"
                                onClick={() => {
                                    const target = pendingNavUrl;
                                    const preserveScroll = pendingNavPreserveScrollRef.current;
                                    setPendingNavUrl(null);
                                    pendingNavPreserveScrollRef.current = false;
                                    if (!target) return;
                                    bypassGuardRef.current = true;
                                    router.visit(target, {
                                        ...(preserveScroll ? { preserveScroll: true } : {}),
                                        onFinish: () => {
                                            bypassGuardRef.current = false;
                                        },
                                    });
                                }}
                                className="inline-flex h-9 items-center rounded-md px-3 text-sm font-medium text-danger hover:bg-danger-soft cursor-pointer"
                            >
                                Discard Changes
                            </button>
                            <div className="flex gap-2">
                                <AlertDialogCancel>Keep Editing</AlertDialogCancel>
                                <AlertDialogAction
                                    onClick={(e) => {
                                        e.preventDefault();
                                        void (async () => {
                                            const ok = await submitGlobal();
                                            if (ok && pendingNavUrl) {
                                                const target = pendingNavUrl;
                                                const preserveScroll =
                                                    pendingNavPreserveScrollRef.current;
                                                setPendingNavUrl(null);
                                                pendingNavPreserveScrollRef.current = false;
                                                bypassGuardRef.current = true;
                                                router.visit(target, {
                                                    ...(preserveScroll
                                                        ? { preserveScroll: true }
                                                        : {}),
                                                    onFinish: () => {
                                                        bypassGuardRef.current = false;
                                                    },
                                                });
                                            }
                                        })();
                                    }}
                                >
                                    Save &amp; Leave
                                </AlertDialogAction>
                            </div>
                        </AlertDialogFooter>
                    </AlertDialogContent>
                </AlertDialog>
            </StudioLayout>

            <SlideoutStackHost />
        </>
    );
}

export default function GlobalsEditPage() {
    return (
        <SlideoutStackProvider>
            <GlobalsEditContent />
        </SlideoutStackProvider>
    );
}
