import * as React from 'react';
import { Head, Link, router, usePage } from '@inertiajs/react';
import {
    AlertTriangle,
    ArrowLeft,
    CheckCircle2,
    ChevronDown,
    ChevronRight,
    Columns2,
    Copy,
    Eye,
    FileClock,
    FileText,
    History,
    Languages,
    Link2,
    Loader2,
    Maximize2,
    MessageSquare,
    Minimize2,
    PanelRight,
    Search,
    SlidersHorizontal,
    Trash2,
    X,
} from 'lucide-react';
import { AiIcon } from '@/components/icons/AiIcon';
import { Controller, useForm as useRhfForm, useWatch, type Path } from 'react-hook-form';
import { toast } from 'sonner';
import {
    BlueprintForm,
    BlueprintSectionTabs,
    findSectionForErrorPath,
    getErrorMessageAtPath,
} from '@/components/fields/BlueprintForm';
import { DateField } from '@/components/fields/DateField';
import { FieldTypeIcon } from '@/components/fields/FieldTypeIcon';
import {
    FieldLocalizationBadges,
    FieldLocalizationContext,
} from '@/components/fields/FieldWrapper';
import { MarkdownField } from '@/components/fields/MarkdownField';
import { SlugField } from '@/components/fields/SlugField';
import type {
    FieldLocalizationRenderMeta,
    FieldRenderContext,
} from '@/components/fields/types';
import {
    ConflictFieldReviewDrawer,
    ConflictResolutionModal,
    type ConflictLatestEntry,
    type EntryConflictState,
} from '@/components/studio/ConflictResolutionModal';
import {
    AiStudioDrawerBody,
    type AiEntryMutationEvent,
    type AiStudioEntryContext,
} from '@/components/studio/AiStudioDrawer';
import { EditorialReadinessCard } from '@/components/studio/EditorialReadinessCard';
import {
    LivePreviewPane,
    loadClickToEditPreference,
} from '@/components/studio/LivePreviewPane';
import {
    PreviewLinkProvider,
    type PreviewBlockHostController,
} from '@/components/studio/PreviewLinkContext';
import {
    LocalizationPanel,
    TranslationChangesDrawer,
    type TranslationReviewSavePayload,
} from '@/components/studio/LocalizationPanel';
import { PresenceAvatarStack, PresenceBanner } from '@/components/studio/PresenceBanner';
import {
    PublishPopover,
    ReviewerActionBar,
    ReviewInspectorCard,
} from '@/components/studio/PublishPopover';
import {
    RevisionsDrawer,
    type RestoredEntryPayload,
} from '@/components/studio/RevisionsDrawer';
import { SiteSwitcher } from '@/components/studio/SiteSwitcher';
import { SlideoutStackHost } from '@/components/studio/SlideoutDrawer';
import {
    SlideoutStackProvider,
    useSlideoutStack,
} from '@/components/studio/SlideoutStackContext';
import { StatusChip } from '@/components/studio/StatusChip';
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
import {
    DropdownMenu,
    DropdownMenuContent,
    DropdownMenuItem,
    DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import { Kbd } from '@/components/ui/kbd';
import { Label } from '@/components/ui/label';
import {
    Select,
    SelectContent,
    SelectItem,
    SelectTrigger,
    SelectValue,
} from '@/components/ui/select';
import { Sheet, SheetContent, SheetDescription, SheetTitle } from '@/components/ui/sheet';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { useEntryAiActions } from '@/hooks/useEntryAiActions';
import { useEntryPresence } from '@/hooks/useEntryPresence';
import { useHotkeys, useSaveScope } from '@/hooks/useHotkeys';
import { useRestoreViewportScroll } from '@/hooks/useRestoreViewportScroll';
import { SplitPreviewLayout } from '@/layouts/SplitPreviewLayout';
import { StudioLayout } from '@/layouts/StudioLayout';
import {
    applyServerErrorsToForm,
    createBlueprintAjvResolver,
    flattenFormErrors,
} from '@/lib/blueprintResolver';
import { copyTextToClipboard } from '@/lib/clipboard';
import { buildCsrfHeaders, buildJsonHeaders, cpFetch } from '@/lib/csrf';
import {
    capturePendingInertiaVisit,
    clearEntryViewportSnapshot,
    clearEntryViewportSnapshotIfSame,
    peekEntryViewportSnapshot,
    replayPendingInertiaVisit,
    resolveEntryClusterRootId,
    saveEntryViewportSnapshot,
    type CapturedPendingVisit,
    type EntryViewportSnapshot,
} from '@/lib/localeSwitchState';
import {
    buildFillSeoMcpPrompt,
    buildTranslateLocalesMcpPrompt,
    resolveSiteDisplayUrl,
} from '@/lib/mcpPrompts';
import { precognitiveValidate } from '@/lib/precognition';
import {
    applyBlockActionToList,
    resolveBlockTarget,
    resolveFieldTarget,
    rhfPathToTemplateFieldPath,
    type BlockQuickAction,
    type PreviewReferencedEntry,
    type PreviewSelectionOrigin,
    type PreviewTarget,
    type ResolvedPreviewBlock,
} from '@/lib/previewClickToEdit';
import { cn } from '@/lib/utils';
import type {
    BlueprintSectionDef,
    ElementSummary,
    EntryEditorPayload,
    EntryFormValues,
    EntryLocale,
    ProvisionalAutosave,
    ResolvedFieldDef,
    TermSummary,
} from '@/types/blueprint';
import type { AssetItemDto } from '@/types/media';
import type { SharedPageProps, SharedSite } from '@/types/inertia';

const INSPECTOR_STORAGE_KEY = 'stoke-inspector-open';
const AUTOSAVE_DEBOUNCE_MS = 30_000;

interface AiStudioLiveSnapshot {
    cpPrefix: string;
    site: string;
    modelTier: string;
    draftOnlyPolicy: boolean;
    entryContext: AiStudioEntryContext;
    onEntryMutated: (mutations: AiEntryMutationEvent[]) => void;
}

interface AiStudioLiveStore {
    getSnapshot: () => AiStudioLiveSnapshot;
    subscribe: (listener: () => void) => () => void;
    update: (next: AiStudioLiveSnapshot) => void;
}

function createAiStudioLiveStore(initial: AiStudioLiveSnapshot): AiStudioLiveStore {
    let current = initial;
    const listeners = new Set<() => void>();
    return {
        getSnapshot: () => current,
        subscribe: (listener) => {
            listeners.add(listener);
            return () => {
                listeners.delete(listener);
            };
        },
        update: (next) => {
            if (Object.is(current, next)) return;
            current = next;
            for (const listener of listeners) {
                listener();
            }
        },
    };
}

function LiveAiStudioDrawerBody({
    store,
    onClose,
}: {
    store: AiStudioLiveStore;
    onClose: () => void;
}) {
    const snapshot = React.useSyncExternalStore(
        store.subscribe,
        store.getSnapshot,
        store.getSnapshot,
    );
    return (
        <AiStudioDrawerBody
            cpPrefix={snapshot.cpPrefix}
            site={snapshot.site}
            modelTier={snapshot.modelTier}
            draftOnlyPolicy={snapshot.draftOnlyPolicy}
            entryContext={snapshot.entryContext}
            onEntryMutated={snapshot.onEntryMutated}
            onClose={onClose}
        />
    );
}

const STATUS_OPTIONS = [
    { value: 'draft', label: 'Draft' },
    { value: 'in_review', label: 'In Review' },
    { value: 'scheduled', label: 'Scheduled' },
    { value: 'published', label: 'Published' },
] as const;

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

function buildInitialFormValues(payload: EntryEditorPayload): EntryFormValues {
    return {
        slug: payload.entry.slug ?? '',
        status: payload.entry.status ?? 'draft',
        publishedAt: payload.entry.publishedAt ?? null,
        blueprint: payload.entry.blueprint ?? payload.blueprint.handle,
        site: payload.entry.site ?? 'default',
        originId: payload.entry.originId ?? null,
        data: { ...(payload.entry.data ?? {}) },
        bodyMarkdown: payload.entry.bodyMarkdown ?? '',
    };
}

function findPromotedTitleField(
    mainSections: readonly BlueprintSectionDef[],
): ResolvedFieldDef | null {
    const primary = mainSections[0];
    if (!primary) return null;
    for (const handle of ['title', 'name', 'heading']) {
        const match = primary.fields.find((f) => f.handle === handle && f.type === 'text');
        if (match) return match;
    }
    return null;
}

function isSeoSection(section: BlueprintSectionDef): boolean {
    const key = section.key.toLowerCase();
    const display = section.display.toLowerCase();
    return key === 'seo' || display === 'seo' || key.includes('search');
}

function sectionHasSeoFields(section: BlueprintSectionDef): boolean {
    return section.fields.some(
        (f) =>
            [
                'seo_meta_title',
                'seo_title',
                'meta_title',
                'seo_meta_description',
                'seo_description',
                'meta_description',
            ].includes(f.handle) ||
            (f.handle === 'seo' && f.type === 'group'),
    );
}

function extractDirectString(
    record: Record<string, unknown> | null | undefined,
    keys: readonly string[],
): string | null {
    if (!record) return null;
    for (const key of keys) {
        const value = record[key];
        if (typeof value === 'string' && value.trim()) {
            return value.trim();
        }
    }
    return null;
}

function extractSeoString(
    data: Record<string, unknown>,
    topLevelSeoKeys: readonly string[],
    nestedSeoKeys: readonly string[],
    fallbackKeys: readonly string[] = [],
): string | null {
    const directSeo = extractDirectString(data, topLevelSeoKeys);
    if (directSeo) return directSeo;

    const seoGroup =
        data.seo && typeof data.seo === 'object' && !Array.isArray(data.seo)
            ? (data.seo as Record<string, unknown>)
            : null;
    const nestedSeo = extractDirectString(seoGroup, nestedSeoKeys);
    if (nestedSeo) return nestedSeo;

    return extractDirectString(data, fallbackKeys);
}

function formatPreviewDate(iso: string | null | undefined): string | null {
    if (!iso) return null;
    const match = iso.match(/^(\d{4})-(\d{2})-(\d{2})/);
    if (!match) return null;
    const months = [
        'Jan',
        'Feb',
        'Mar',
        'Apr',
        'May',
        'Jun',
        'Jul',
        'Aug',
        'Sep',
        'Oct',
        'Nov',
        'Dec',
    ];
    const mIdx = Number.parseInt(match[2], 10) - 1;
    const day = Number.parseInt(match[3], 10);
    if (mIdx < 0 || mIdx > 11) return null;
    return `${months[mIdx]} ${day}, ${match[1]}`;
}

function extractConflictPayload(
    rawData: unknown,
    localValues: EntryFormValues,
): EntryConflictState | null {
    if (!rawData || typeof rawData !== 'object') {
        return null;
    }
    const record = rawData as Record<string, unknown>;
    if (record.error !== 'etag_mismatch' || !record.latest || typeof record.latest !== 'object') {
        return null;
    }
    const latest = record.latest as ConflictLatestEntry;
    if (typeof latest.etag !== 'string') {
        return null;
    }
    return {
        expected: typeof record.expected === 'string' ? record.expected : '',
        actual: typeof record.actual === 'string' ? record.actual : latest.etag,
        message:
            typeof record.message === 'string'
                ? record.message
                : 'This entry was modified since you opened it.',
        latest,
        localValues,
    };
}

function EntryEditorWorkspace(props: EntryEditorPayload) {
    const {
        mode,
        collection,
        blueprint,
        jsonSchema,
        entry,
        locales,
        hydratedRelations,
        colorPresets,
        submitUrl,
        deleteUrl,
    } = props;

    const page = usePage<SharedPageProps>();
    const activeSite = page.props.activeSite;
    const cpPrefix = (page.props.brand?.cpPrefix ?? '/cp').replace(/\/+$/, '');
    const aiConfig = page.props.ai;
    const aiEnabled = Boolean(aiConfig?.enabled);
    const aiTextReady = Boolean(aiEnabled && aiConfig?.capabilities?.text);
    const aiClassifyReady = Boolean(aiEnabled && aiConfig?.capabilities?.classification);
    const {
        layers: slideoutLayers,
        openEntrySlideout,
        openCustomSlideout,
        requestClose: requestCloseSlideout,
        hasDirtySlideouts,
    } = useSlideoutStack();

    const mainSections = React.useMemo(
        () => blueprint.sections.filter((s) => s.placement === 'main'),
        [blueprint.sections],
    );
    const sidebarSections = React.useMemo(
        () => blueprint.sections.filter((s) => s.placement === 'sidebar'),
        [blueprint.sections],
    );
    const allFields = React.useMemo(
        () => blueprint.sections.flatMap((s) => s.fields),
        [blueprint.sections],
    );
    const promotedTitleField = React.useMemo(
        () => findPromotedTitleField(mainSections),
        [mainSections],
    );
    const hasBodyFieldInMain = React.useMemo(
        () =>
            mainSections.some((s) =>
                s.fields.some(
                    (f) =>
                        f.handle === 'body' ||
                        f.handle === 'content' ||
                        f.type === 'markdown' ||
                        f.type === 'aesop',
                ),
            ),
        [mainSections],
    );

    const clusterRootId = React.useMemo(
        () => resolveEntryClusterRootId(entry, locales, props.localization),
        [entry, locales, props.localization],
    );

    const [initialViewport] = React.useState<EntryViewportSnapshot | null>(() =>
        clusterRootId
            ? peekEntryViewportSnapshot({
                  collection: collection.handle,
                  clusterRootId,
                  entryId: entry.id ?? null,
                  site: entry.site,
              })
            : null,
    );

    const [activeTab, setActiveTab] = React.useState<string>(() => {
        const savedTab = initialViewport?.activeTab;
        if (savedTab && mainSections.some((section) => section.key === savedTab)) {
            return savedTab;
        }
        return mainSections[0]?.key ?? '';
    });
    const [focusMode, setFocusMode] = React.useState<boolean>(
        () => initialViewport?.focusMode ?? false,
    );
    const [splitPreviewOpen, setSplitPreviewOpen] = React.useState<boolean>(
        () => initialViewport?.splitPreviewOpen ?? false,
    );
    const [splitDetailsOpen, setSplitDetailsOpen] = React.useState<boolean>(
        () => initialViewport?.splitDetailsOpen ?? false,
    );
    const [clickToEditEnabled, setClickToEditEnabled] = React.useState<boolean>(() =>
        loadClickToEditPreference(),
    );
    const [previewHasMarkers, setPreviewHasMarkers] = React.useState(false);
    const [selectedPreviewTarget, setSelectedPreviewTarget] =
        React.useState<PreviewTarget | null>(null);
    const [previewSelectionOrigin, setPreviewSelectionOrigin] =
        React.useState<PreviewSelectionOrigin | null>(null);
    const [livePreviewUri, setLivePreviewUri] = React.useState<string | null>(entry.uri ?? null);
    const [revisionsOpen, setRevisionsOpen] = React.useState(false);
    const [revisionCount, setRevisionCount] = React.useState<number>(props.revisionCount ?? 0);
    const [activeAutosave, setActiveAutosave] = React.useState<ProvisionalAutosave | null>(
        props.provisionalAutosave ?? null,
    );
    const [pendingAutosaveBanner, setPendingAutosaveBanner] =
        React.useState<ProvisionalAutosave | null>(props.provisionalAutosave ?? null);
    const [discardingAutosave, setDiscardingAutosave] = React.useState(false);
    const [mobileDetailsOpen, setMobileDetailsOpen] = React.useState(false);
    const [deleteDialogOpen, setDeleteDialogOpen] = React.useState(false);
    const [deleting, setDeleting] = React.useState(false);
    const [saving, setSaving] = React.useState(false);
    const savingRef = React.useRef(false);
    savingRef.current = saving;

    // T5.3: Optimistic concurrency ETag + 409 conflict modal / field review drawer state.
    const [currentEtag, setCurrentEtag] = React.useState<string | null>(entry.etag ?? null);
    const [conflictState, setConflictState] = React.useState<EntryConflictState | null>(null);
    const [conflictModalOpen, setConflictModalOpen] = React.useState(false);
    const [conflictDrawerOpen, setConflictDrawerOpen] = React.useState(false);
    const [conflictDrawerReadOnly, setConflictDrawerReadOnly] = React.useState(false);

    // T5.4: Durable publishing / editorial review action state.
    const [workflowBusy, setWorkflowBusy] = React.useState(false);
    const workflowBusyRef = React.useRef(false);
    workflowBusyRef.current = workflowBusy;
    const [publishPopoverOpen, setPublishPopoverOpen] = React.useState(false);

    // T5.8: Multi-site localization creation + translation changes review drawer state.
    const [localizingSite, setLocalizingSite] = React.useState<string | null>(null);
    const [translationDrawerOpen, setTranslationDrawerOpen] = React.useState(false);
    const [savingTranslation, setSavingTranslation] = React.useState(false);

    // T5.3: Multi-user live presence over Reverb (`cp.entry.{collection}.{id}`).
    const { coEditors, isConnected: presenceConnected } = useEntryPresence({
        collection: collection.handle,
        entryId: entry.id,
        currentUserId: page.props.auth?.user?.id,
        enabled: mode === 'edit',
    });

    const [inspectorOpen, setInspectorOpen] = React.useState<boolean>(() => {
        if (typeof window === 'undefined') return true;
        try {
            const stored = window.localStorage.getItem(INSPECTOR_STORAGE_KEY);
            return stored === null ? true : stored === 'true';
        } catch {
            return true;
        }
    });

    const toggleInspector = React.useCallback(() => {
        setFocusMode(false);
        setInspectorOpen((prev) => {
            const next = !prev;
            try {
                window.localStorage.setItem(INSPECTOR_STORAGE_KEY, String(next));
            } catch {
                // Ignore storage errors.
            }
            return next;
        });
    }, []);

    const toggleFocusMode = React.useCallback(() => {
        setSplitPreviewOpen(false);
        setSplitDetailsOpen(false);
        setSelectedPreviewTarget(null);
        setFocusMode((prev) => !prev);
    }, []);

    const toggleSplitPreview = React.useCallback(() => {
        setFocusMode(false);
        setSplitPreviewOpen((prev) => {
            if (prev) {
                setSplitDetailsOpen(false);
                setSelectedPreviewTarget(null);
            }
            return !prev;
        });
    }, []);

    // Relation summary maps updated live when SlideoutDrawers save or new terms are created.
    const [entriesByRef, setEntriesByRef] = React.useState<Record<string, ElementSummary>>(
        () => hydratedRelations?.entries ?? {},
    );
    const [termsByRef, setTermsByRef] = React.useState<Record<string, TermSummary>>(
        () => hydratedRelations?.terms ?? {},
    );
    const [assetsByPath, setAssetsByPath] = React.useState<Record<string, AssetItemDto>>(
        () => hydratedRelations?.assets ?? {},
    );

    React.useEffect(() => {
        setEntriesByRef(hydratedRelations?.entries ?? {});
        setTermsByRef(hydratedRelations?.terms ?? {});
        setAssetsByPath(hydratedRelations?.assets ?? {});
    }, [hydratedRelations]);

    // Memoize compiled AJV Draft 2020-12 validator by blueprint key + entry etag (`R4.1 §3.2`).
    const resolver = React.useMemo(
        () =>
            createBlueprintAjvResolver<EntryFormValues>(allFields, jsonSchema, {
                validateSlug: true,
            }),
        // eslint-disable-next-line react-hooks/exhaustive-deps
        [blueprint.key, entry.etag, jsonSchema],
    );

    const form = useRhfForm<EntryFormValues>({
        resolver,
        defaultValues: buildInitialFormValues(props),
        shouldUnregister: false,
        mode: 'onSubmit',
        reValidateMode: 'onChange',
    });

    const lastEntrySignatureRef = React.useRef(
        `${collection.handle}:${blueprint.key}:${entry.id ?? 'new'}:${entry.etag ?? ''}:${entry.site}`,
    );
    React.useEffect(() => {
        const nextSig = `${collection.handle}:${blueprint.key}:${entry.id ?? 'new'}:${entry.etag ?? ''}:${entry.site}`;
        if (nextSig !== lastEntrySignatureRef.current) {
            lastEntrySignatureRef.current = nextSig;
            form.reset(buildInitialFormValues(props));
            setCurrentEtag(entry.etag ?? null);
            setLivePreviewUri(entry.uri ?? null);
            setRevisionCount(props.revisionCount ?? 0);
            setActiveAutosave(props.provisionalAutosave ?? null);
            setPendingAutosaveBanner(props.provisionalAutosave ?? null);
        }
    }, [
        blueprint.key,
        collection.handle,
        entry.etag,
        entry.id,
        entry.site,
        entry.uri,
        form,
        props,
        props.provisionalAutosave,
        props.revisionCount,
    ]);

    const watchedData =
        (useWatch({ control: form.control, name: 'data' }) as
            | Record<string, unknown>
            | undefined) ?? {};
    const watchedSlug = useWatch({ control: form.control, name: 'slug' }) ?? '';
    const watchedStatus = useWatch({ control: form.control, name: 'status' }) ?? entry.status;
    const watchedPublishedAt = useWatch({ control: form.control, name: 'publishedAt' });
    const watchedBodyMarkdown = useWatch({ control: form.control, name: 'bodyMarkdown' }) ?? '';
    const watchedBlueprint = useWatch({ control: form.control, name: 'blueprint' }) || entry.blueprint;
    const watchedOriginId = useWatch({ control: form.control, name: 'originId' }) ?? entry.originId ?? null;

    const displayTitleText = promotedTitleField
        ? typeof watchedData[promotedTitleField.handle] === 'string'
            ? (watchedData[promotedTitleField.handle] as string)
            : ''
        : typeof watchedData.title === 'string'
          ? watchedData.title
          : entry.slug;

    const pageHeadingTitle =
        displayTitleText.trim() ||
        (mode === 'create' ? `New ${collection.singularTitle}` : entry.slug || 'Untitled');

    const isDirty = form.formState.isDirty;
    const dirtyCount = React.useMemo(() => {
        if (!isDirty) return 0;
        return Math.max(1, countDirtyLeaves(form.formState.dirtyFields));
    }, [form.formState.dirtyFields, isDirty]);

    const flattenedErrors = React.useMemo(
        () => flattenFormErrors(form.formState.errors),
        [form.formState.errors],
    );

    // Refs for dual navigation guard (`beforeunload` + `router.on('before')`, `R4.1 §5.4`).
    const isOwnSaveVisitRef = React.useRef(false);
    const bypassLeaveGuardRef = React.useRef(false);
    const autosaveAbortRef = React.useRef<AbortController | null>(null);
    const autosaveSeqRef = React.useRef(0);
    const precognitionRequestsRef = React.useRef<
        Map<string, { controller: AbortController; seq: number }>
    >(new Map());
    const precognitionErrorFieldsRef = React.useRef<Set<string>>(new Set());
    const precognitionSeqCounterRef = React.useRef(0);
    const abortAllPrecognitionRequests = React.useCallback(() => {
        const activePrecognition = precognitionRequestsRef.current;
        for (const entryReq of activePrecognition.values()) {
            entryReq.controller.abort();
        }
        activePrecognition.clear();
        precognitionErrorFieldsRef.current.clear();
    }, []);
    const abortPrecognitionField = React.useCallback((fieldKey: string) => {
        const activePrecognition = precognitionRequestsRef.current;
        const existing = activePrecognition.get(fieldKey);
        if (existing) {
            existing.controller.abort();
            activePrecognition.delete(fieldKey);
        }
    }, []);
    React.useEffect(() => {
        const activePrecognition = precognitionRequestsRef.current;
        return () => {
            autosaveAbortRef.current?.abort();
            for (const entryReq of activePrecognition.values()) {
                entryReq.controller.abort();
            }
            activePrecognition.clear();
        };
    }, []);
    const [pendingNavigationVisit, setPendingNavigationVisit] =
        React.useState<CapturedPendingVisit | null>(null);
    const [savingAndLeaving, setSavingAndLeaving] = React.useState(false);

    const canvasRef = React.useRef<HTMLDivElement | null>(null);
    const inspectorRef = React.useRef<HTMLElement | null>(null);
    const splitDetailsSheetRef = React.useRef<HTMLElement | null>(null);
    const splitDetailsScrollRef = React.useRef<HTMLDivElement | null>(null);
    const titleTextareaRef = React.useRef<HTMLTextAreaElement | null>(null);
    const blockHostsRef = React.useRef<Map<string, PreviewBlockHostController>>(new Map());
    const suppressEditorFocusSyncUntilRef = React.useRef<number>(0);

    const registerBlockHost = React.useCallback(
        (ownerKey: string, controller: PreviewBlockHostController) => {
            blockHostsRef.current.set(ownerKey, controller);
        },
        [],
    );

    const unregisterBlockHost = React.useCallback((ownerKey: string) => {
        blockHostsRef.current.delete(ownerKey);
    }, []);

    const clickToEditOverlaysActive =
        splitPreviewOpen && clickToEditEnabled && previewHasMarkers;

    const activeLinkedFieldPath = React.useMemo(() => {
        if (!clickToEditOverlaysActive || selectedPreviewTarget?.kind !== 'field') {
            return null;
        }
        return resolveFieldTarget(
            blueprint,
            selectedPreviewTarget.fieldPath,
            selectedPreviewTarget.labelOverride,
        ).rhfPath;
    }, [blueprint, clickToEditOverlaysActive, selectedPreviewTarget]);

    const activeLinkedBlockId = React.useMemo(() => {
        if (!clickToEditOverlaysActive || selectedPreviewTarget?.kind !== 'block') {
            return null;
        }
        const resolved = resolveBlockTarget(
            blueprint,
            watchedData,
            selectedPreviewTarget.blockId,
            selectedPreviewTarget.blockType,
            selectedPreviewTarget.blockField,
        );
        return resolved?.blockId ?? selectedPreviewTarget.blockId;
    }, [blueprint, clickToEditOverlaysActive, selectedPreviewTarget, watchedData]);

    const previewLinkContextValue = React.useMemo(
        () => ({
            linkedFieldPath: activeLinkedFieldPath,
            linkedBlockId: activeLinkedBlockId,
            registerBlockHost,
            unregisterBlockHost,
        }),
        [activeLinkedBlockId, activeLinkedFieldPath, registerBlockHost, unregisterBlockHost],
    );

    // Close the floating right-edge Details sheet on Esc (unless a nested modal/dialog/popover/drawer is open).
    React.useEffect(() => {
        if (!splitPreviewOpen || !splitDetailsOpen) {
            return undefined;
        }
        const onKeyDown = (event: KeyboardEvent) => {
            if (event.key !== 'Escape' || event.defaultPrevented) {
                return;
            }
            const hasBlockingPopoverOrAlert = Boolean(
                document.querySelector(
                    '[data-slideout-drawer], [role="alertdialog"], [role="listbox"], [role="menu"], [data-radix-popper-content-wrapper], [cmdk-dialog], [data-slot="sheet-content"], [data-slot="dialog-content"]',
                ),
            );
            const hasOtherDialog = Array.from(document.querySelectorAll('[role="dialog"]')).some(
                (el) => el !== splitDetailsSheetRef.current,
            );
            if (hasBlockingPopoverOrAlert || hasOtherDialog) {
                return;
            }
            event.preventDefault();
            setSplitDetailsOpen(false);
        };
        window.addEventListener('keydown', onKeyDown);
        return () => window.removeEventListener('keydown', onKeyDown);
    }, [splitDetailsOpen, splitPreviewOpen]);

    const pullParentWindowFocus = React.useCallback(() => {
        if (
            typeof window !== 'undefined' &&
            typeof window.focus === 'function' &&
            typeof navigator !== 'undefined' &&
            !/jsdom/i.test(navigator.userAgent ?? '')
        ) {
            try {
                window.focus();
            } catch {
                // Ignore focus restrictions.
            }
        }
    }, []);

    const focusEditorFieldByRhfPath = React.useCallback(
        (rhfPath: string, inDetailsSheet: boolean) => {
            const escapeCss = (val: string) =>
                typeof CSS !== 'undefined' && typeof CSS.escape === 'function'
                    ? CSS.escape(val)
                    : val.replace(/["\\]/g, '\\$&');

            const performFocus = () => {
                const root: ParentNode =
                    (inDetailsSheet ? splitDetailsSheetRef.current : canvasRef.current) ??
                    document;
                const anchor =
                    root.querySelector<HTMLElement>(`[data-field-path="${escapeCss(rhfPath)}"]`) ??
                    document.querySelector<HTMLElement>(
                        `[data-field-path="${escapeCss(rhfPath)}"]`,
                    );
                if (!anchor) return;
                if (typeof anchor.scrollIntoView === 'function') {
                    try {
                        anchor.scrollIntoView({ behavior: 'smooth', block: 'center' });
                    } catch {
                        // Ignore scroll errors in JSDOM.
                    }
                }
                const focusTarget =
                    anchor.querySelector<HTMLElement>('[data-field-focus-target]') ??
                    anchor.querySelector<HTMLElement>(
                        'textarea:not([disabled]), input:not([type="hidden"]):not([disabled]), select:not([disabled]), [contenteditable="true"], button[role="combobox"]:not([disabled]), button:not([disabled])',
                    );
                if (focusTarget && typeof focusTarget.focus === 'function') {
                    pullParentWindowFocus();
                    try {
                        focusTarget.focus({ preventScroll: true });
                    } catch {
                        focusTarget.focus();
                    }
                }
            };

            requestAnimationFrame(() => {
                requestAnimationFrame(performFocus);
            });
        },
        [pullParentWindowFocus],
    );

    const focusEditorBlockById = React.useCallback(
        (blockId: string, inDetailsSheet = false) => {
            const escapeCss = (val: string) =>
                typeof CSS !== 'undefined' && typeof CSS.escape === 'function'
                    ? CSS.escape(val)
                    : val.replace(/["\\]/g, '\\$&');

            const expandMountedHosts = () => {
                for (const controller of blockHostsRef.current.values()) {
                    controller.expandBlock(blockId);
                }
            };

            expandMountedHosts();

            const performFocus = () => {
                const root: ParentNode =
                    (inDetailsSheet ? splitDetailsSheetRef.current : canvasRef.current) ??
                    document;
                const card =
                    root.querySelector<HTMLElement>(`[data-block-id="${escapeCss(blockId)}"]`) ??
                    document.querySelector<HTMLElement>(`[data-block-id="${escapeCss(blockId)}"]`);
                if (!card) return;
                if (typeof card.scrollIntoView === 'function') {
                    try {
                        card.scrollIntoView({ behavior: 'smooth', block: 'center' });
                    } catch {
                        // Ignore scroll errors in JSDOM.
                    }
                }
                const bodyContainer = card.querySelector<HTMLElement>('[data-block-body]') ?? card;
                const focusTarget = bodyContainer.querySelector<HTMLElement>(
                    'textarea:not([disabled]), input:not([type="hidden"]):not([disabled]), select:not([disabled]), [contenteditable="true"], button[role="combobox"]:not([disabled])',
                );
                if (focusTarget && typeof focusTarget.focus === 'function') {
                    pullParentWindowFocus();
                    try {
                        focusTarget.focus({ preventScroll: true });
                    } catch {
                        focusTarget.focus();
                    }
                }
            };

            // Re-run `expandMountedHosts()` after a newly switched tab or opened Details sheet mounts,
            // then focus the expanded block body on the following animation frame.
            requestAnimationFrame(() => {
                expandMountedHosts();
                requestAnimationFrame(performFocus);
            });
        },
        [pullParentWindowFocus],
    );

    // Preview -> Editor click jump (`frame:br0qt008pt`, `frame:2w7gt43uej`).
    const [previewRefreshTick, setPreviewRefreshTick] = React.useState(0);

    const handleOpenPreviewReferencedEntry = React.useCallback(
        (refEntry: PreviewReferencedEntry) => {
            setSelectedPreviewTarget(null);
            setPreviewSelectionOrigin(null);
            openEntrySlideout({
                title: `${refEntry.canEdit ? 'Edit' : 'View'} ${refEntry.blueprintTitle} · ${refEntry.title}`,
                parentTitle: collection.title,
                collection: refEntry.collection,
                entryId: refEntry.id,
                jsonUrl: refEntry.jsonUrl,
                editUrl: refEntry.editUrl,
                onSaved: (updated) => {
                    setEntriesByRef((prev) => ({
                        ...prev,
                        [updated.id]: updated,
                        [updated.slug]: updated,
                    }));
                    setPreviewRefreshTick((tick) => tick + 1);
                },
            });
        },
        [collection.title, openEntrySlideout],
    );

    const handleSelectPreviewTarget = React.useCallback(
        (target: PreviewTarget | null) => {
            if (!target || target.kind === 'entry') {
                setSelectedPreviewTarget(null);
                setPreviewSelectionOrigin(null);
                return;
            }

            suppressEditorFocusSyncUntilRef.current = Date.now() + 300;
            setPreviewSelectionOrigin('preview');

            if (target.kind === 'field') {
                const resolved = resolveFieldTarget(
                    blueprint,
                    target.fieldPath,
                    target.labelOverride,
                );
                setSelectedPreviewTarget({
                    kind: 'field',
                    fieldPath: resolved.handle,
                    labelOverride: target.labelOverride ?? null,
                });

                if (resolved.placement === 'inspector' || resolved.placement === 'sidebar') {
                    const isMobileViewport =
                        typeof window !== 'undefined' &&
                        window.innerWidth > 0 &&
                        window.innerWidth < 1024;
                    if (isMobileViewport) {
                        setMobileDetailsOpen(true);
                    } else {
                        setSplitDetailsOpen(true);
                    }
                    focusEditorFieldByRhfPath(resolved.rhfPath, !isMobileViewport);
                } else {
                    setSplitDetailsOpen(false);
                    if (resolved.sectionKey && resolved.sectionKey !== activeTab) {
                        setActiveTab(resolved.sectionKey);
                    }
                    focusEditorFieldByRhfPath(resolved.rhfPath, false);
                }
                return;
            }

            const currentData = (form.getValues('data') as Record<string, unknown>) ?? {};
            const resolvedBlock = resolveBlockTarget(
                blueprint,
                currentData,
                target.blockId,
                target.blockType,
                target.blockField,
            );
            const canonicalBlockId = resolvedBlock?.blockId ?? target.blockId;

            setSelectedPreviewTarget({
                kind: 'block',
                blockId: canonicalBlockId,
                blockType: resolvedBlock?.blockType ?? target.blockType ?? null,
                blockField: resolvedBlock?.fieldPath ?? target.blockField ?? null,
            });

            if (resolvedBlock?.placement === 'sidebar') {
                const isMobileViewport =
                    typeof window !== 'undefined' &&
                    window.innerWidth > 0 &&
                    window.innerWidth < 1024;
                if (isMobileViewport) {
                    setMobileDetailsOpen(true);
                } else {
                    setSplitDetailsOpen(true);
                }
                focusEditorBlockById(canonicalBlockId, !isMobileViewport);
            } else {
                setSplitDetailsOpen(false);
                if (resolvedBlock?.sectionKey && resolvedBlock.sectionKey !== activeTab) {
                    setActiveTab(resolvedBlock.sectionKey);
                }
                focusEditorBlockById(canonicalBlockId, false);
            }
        },
        [activeTab, blueprint, focusEditorBlockById, focusEditorFieldByRhfPath, form],
    );

    // Editor -> Preview focus sync (updates selected overlay in preview when focusing a field/block).
    const handleEditorFocusCapture = React.useCallback(
        (event: React.FocusEvent<HTMLElement>) => {
            if (!splitPreviewOpen || !clickToEditEnabled || !previewHasMarkers) {
                return;
            }
            if (Date.now() < suppressEditorFocusSyncUntilRef.current) {
                return;
            }
            const target = event.target instanceof Element ? event.target : null;
            if (!target) return;

            const blockCard = target.closest<HTMLElement>('[data-block-id]');
            if (blockCard) {
                const blockId = blockCard.getAttribute('data-block-id')?.trim();
                if (blockId) {
                    const blockType =
                        blockCard.getAttribute('data-replicator-block') ??
                        blockCard.getAttribute('data-stoke-set') ??
                        null;
                    setPreviewSelectionOrigin('editor');
                    setSelectedPreviewTarget({
                        kind: 'block',
                        blockId,
                        blockType,
                    });
                    return;
                }
            }

            const fieldWrap = target.closest<HTMLElement>('[data-field-path]');
            if (fieldWrap) {
                const rhfPath = fieldWrap.getAttribute('data-field-path')?.trim();
                if (rhfPath) {
                    setPreviewSelectionOrigin('editor');
                    setSelectedPreviewTarget({
                        kind: 'field',
                        fieldPath: rhfPathToTemplateFieldPath(rhfPath),
                    });
                }
            }
        },
        [clickToEditEnabled, previewHasMarkers, splitPreviewOpen],
    );

    // Server-side Precognition check on blur for slug (`duplicate_uri`), `unique_in_collection`,
    // and relation (`entries`/`terms`) fields — writing directly into existing field error slots.
    const precognitiveFieldPaths = React.useMemo(() => {
        const paths = new Set<string>();
        const walk = (fields: readonly ResolvedFieldDef[], prefix: string) => {
            for (const field of fields) {
                const path = `${prefix}.${field.handle}`;
                const hasUniqueRule = Boolean(
                    field.validate?.some((rule) => rule.rule === 'unique_in_collection'),
                );
                if (
                    field.type === 'slug' ||
                    field.type === 'entries' ||
                    field.type === 'terms' ||
                    hasUniqueRule
                ) {
                    paths.add(path);
                }
                if (field.type === 'group' && field.fields?.length) {
                    walk(field.fields, path);
                }
            }
        };
        walk(allFields, 'data');
        return paths;
    }, [allFields]);

    const snapshotPrecognitionFields = React.useCallback(
        (values: EntryFormValues, fields: readonly string[], slugOverride?: string): string => {
            const snapshot: Record<string, unknown> = {};
            for (const field of fields) {
                if (field === 'slug') {
                    snapshot[field] = (slugOverride ?? values.slug ?? '').trim();
                    continue;
                }
                const parts = field.split('.');
                let current: unknown = values;
                for (const part of parts) {
                    if (current === null || current === undefined || typeof current !== 'object') {
                        current = undefined;
                        break;
                    }
                    current = (current as Record<string, unknown>)[part];
                }
                snapshot[field] = current;
            }
            return JSON.stringify(snapshot);
        },
        [],
    );

    // Abort in-flight Precognition checks and clear stale precognitive errors when validated fields change.
    React.useEffect(() => {
        const subscription = form.watch((_values, { name }) => {
            if (!name) return;
            for (const activeKey of Array.from(precognitionRequestsRef.current.keys())) {
                if (name === activeKey || name.startsWith(`${activeKey}.`)) {
                    abortPrecognitionField(activeKey);
                }
            }
            for (const errField of Array.from(precognitionErrorFieldsRef.current)) {
                if (name === errField || name.startsWith(`${errField}.`)) {
                    precognitionErrorFieldsRef.current.delete(errField);
                    form.clearErrors(errField as Path<EntryFormValues>);
                }
            }
        });
        return () => subscription.unsubscribe();
    }, [abortPrecognitionField, form]);

    const runPrecognitiveCheck = React.useCallback(
        async (fields: string[], slugOverride?: string) => {
            if (savingRef.current || workflowBusyRef.current || !submitUrl || fields.length === 0) {
                return;
            }
            const writable =
                mode === 'create'
                    ? collection.permissions.canCreate
                    : collection.permissions.canEdit;
            if (!writable) return;

            const values = form.getValues();
            const effectiveSlug = (slugOverride ?? values.slug ?? '').trim();
            if (fields.length === 1 && fields[0] === 'slug' && !effectiveSlug) {
                abortPrecognitionField('slug');
                precognitionErrorFieldsRef.current.delete('slug');
                form.clearErrors('slug');
                return;
            }

            const valueSnapshot = snapshotPrecognitionFields(values, fields, slugOverride);
            const requestKey = fields.join(',');
            const activeRequests = precognitionRequestsRef.current;
            activeRequests.get(requestKey)?.controller.abort();
            const controller = new AbortController();
            const seq = ++precognitionSeqCounterRef.current;
            activeRequests.set(requestKey, { controller, seq });

            try {
                const result = await precognitiveValidate({
                    url: submitUrl,
                    method: mode === 'create' ? 'POST' : 'PUT',
                    payload: {
                        slug: effectiveSlug,
                        status: values.status || entry.status,
                        publishedAt: values.publishedAt ?? null,
                        blueprint: values.blueprint || entry.blueprint,
                        site: values.site || entry.site,
                        originId: values.originId ?? null,
                        data: values.data ?? {},
                        bodyMarkdown: values.bodyMarkdown ?? '',
                    },
                    validateOnly: fields,
                    signal: controller.signal,
                    cpPrefix,
                });

                const latest = activeRequests.get(requestKey);
                if (
                    controller.signal.aborted ||
                    savingRef.current ||
                    workflowBusyRef.current ||
                    !latest ||
                    latest.seq !== seq
                ) {
                    return;
                }

                // Discard stale Precognition results if any validated field value changed while in flight.
                const currentSnapshot = snapshotPrecognitionFields(form.getValues(), fields);
                if (currentSnapshot !== valueSnapshot) {
                    return;
                }

                if (result.ok) {
                    for (const field of fields) {
                        precognitionErrorFieldsRef.current.delete(field);
                        form.clearErrors(field as Path<EntryFormValues>);
                    }
                } else if (result.status === 422) {
                    // Clear each validated field (including stale indexed entries like `data.related.0`)
                    // before hydrating the latest server errors for that field or its descendants.
                    for (const field of fields) {
                        form.clearErrors(field as Path<EntryFormValues>);
                    }
                    applyServerErrorsToForm(result.errors, form.setError);
                    for (const field of fields) {
                        precognitionErrorFieldsRef.current.add(field);
                    }
                }
            } catch {
                // Ignore transient abort/network errors during background blur checks.
            } finally {
                if (activeRequests.get(requestKey)?.seq === seq) {
                    activeRequests.delete(requestKey);
                }
            }
        },
        [
            abortPrecognitionField,
            collection.permissions.canCreate,
            collection.permissions.canEdit,
            cpPrefix,
            entry.blueprint,
            entry.site,
            entry.status,
            form,
            mode,
            snapshotPrecognitionFields,
            submitUrl,
        ],
    );

    const handleEditorBlurCapture = React.useCallback(
        (event: React.FocusEvent<HTMLElement>) => {
            const target = event.target instanceof Element ? event.target : null;
            if (!target) return;
            const fieldWrap = target.closest<HTMLElement>('[data-field-path]');
            if (!fieldWrap) return;
            if (event.relatedTarget instanceof Node && fieldWrap.contains(event.relatedTarget)) {
                return;
            }
            if (
                event.relatedTarget instanceof Element &&
                event.relatedTarget.closest(
                    '[data-radix-popper-content-wrapper], [data-stoke-floating-overlay]',
                )
            ) {
                return;
            }
            const rhfPath = fieldWrap.getAttribute('data-field-path')?.trim();
            if (!rhfPath || rhfPath === 'slug') {
                return;
            }
            if (precognitiveFieldPaths.has(rhfPath)) {
                void runPrecognitiveCheck([rhfPath]);
            }
        },
        [precognitiveFieldPaths, runPrecognitiveCheck],
    );

    const handleMarkersAvailableChange = React.useCallback((hasMarkers: boolean) => {
        setPreviewHasMarkers(hasMarkers);
        if (!hasMarkers) {
            setSelectedPreviewTarget(null);
            setPreviewSelectionOrigin(null);
        }
    }, []);

    // Auto-grow the Ghost-style borderless display title textarea.
    React.useLayoutEffect(() => {
        const el = titleTextareaRef.current;
        if (!el) return;
        el.style.height = 'auto';
        el.style.height = `${el.scrollHeight}px`;
    }, [displayTitleText, activeTab, focusMode]);

    // Restore preserved scroll positions after switching between sibling localizations.
    useRestoreViewportScroll(
        initialViewport,
        (snapshot) => {
            if (canvasRef.current) {
                canvasRef.current.scrollTop = snapshot.canvasScrollTop;
                canvasRef.current.scrollLeft = snapshot.canvasScrollLeft;
            }
            if (inspectorRef.current) {
                inspectorRef.current.scrollTop = snapshot.inspectorScrollTop;
            }
            if (splitDetailsScrollRef.current) {
                splitDetailsScrollRef.current.scrollTop = snapshot.splitDetailsScrollTop;
            }
            if (
                typeof window !== 'undefined' &&
                typeof window.scrollTo === 'function' &&
                (snapshot.windowScrollX > 0 || snapshot.windowScrollY > 0)
            ) {
                try {
                    window.scrollTo(snapshot.windowScrollX, snapshot.windowScrollY);
                } catch {
                    // Ignore scrollTo errors in jsdom.
                }
            }
        },
        clearEntryViewportSnapshotIfSame,
        clearEntryViewportSnapshot,
    );

    // Jump to a validation error field, switching tabs or opening Meta Inspector if needed.
    const jumpToErrorPath = React.useCallback(
        (errorPath: string) => {
            const loc = findSectionForErrorPath(blueprint, errorPath);
            if (loc.placement === 'main' && loc.sectionKey) {
                setActiveTab(loc.sectionKey);
            } else if (loc.placement === 'inspector' || loc.placement === 'sidebar') {
                setFocusMode(false);
                setInspectorOpen(true);
                if (typeof window !== 'undefined' && window.innerWidth < 1024) {
                    setMobileDetailsOpen(true);
                }
            }

            requestAnimationFrame(() => {
                const escaped =
                    typeof CSS !== 'undefined' && typeof CSS.escape === 'function'
                        ? CSS.escape(errorPath)
                        : errorPath.replace(/"/g, '\\"');
                const anchor = document.querySelector<HTMLElement>(
                    `[data-field-path="${escaped}"]`,
                );
                if (anchor) {
                    anchor.scrollIntoView({ behavior: 'smooth', block: 'center' });
                    const focusable = anchor.querySelector<HTMLElement>(
                        'input, textarea, select, button, [tabindex="0"]',
                    );
                    focusable?.focus({ preventScroll: true });
                }
            });
        },
        [blueprint],
    );

    const notifyValidationErrors = React.useCallback(
        (firstPath: string | null, count: number) => {
            if (firstPath) {
                jumpToErrorPath(firstPath);
            }
            toast.error(
                `${count} ${count === 1 ? 'field needs' : 'fields need'} attention`,
                {
                    id: 'entry-validation-summary',
                    action: firstPath
                        ? {
                              label: 'Jump to first ↵',
                              onClick: () => jumpToErrorPath(firstPath),
                          }
                        : undefined,
                },
            );
        },
        [jumpToErrorPath],
    );

    const submitEntryValues = React.useCallback(
        (
            validValues: EntryFormValues,
            overrideStatus?: string,
            etagOverride?: string | null,
            extraPayload?: {
                publishedAt?: string | null;
                reviewerId?: number | null;
                note?: string;
            },
        ): Promise<boolean> => {
            if (saving) return Promise.resolve(false);
            abortAllPrecognitionRequests();
            return new Promise<boolean>((resolve) => {
                let settled = false;
                const finish = (outcome: boolean) => {
                    if (!settled) {
                        settled = true;
                        resolve(outcome);
                    }
                };
                const finalStatus = overrideStatus ?? validValues.status;
                const finalPublishedAt =
                    extraPayload?.publishedAt !== undefined
                        ? extraPayload.publishedAt
                        : validValues.publishedAt;
                const submittedValues: EntryFormValues = {
                    ...validValues,
                    status: finalStatus,
                    publishedAt: finalPublishedAt,
                };
                const effectiveEtag =
                    etagOverride !== undefined ? etagOverride : currentEtag;

                savingRef.current = true;
                setSaving(true);
                isOwnSaveVisitRef.current = true;

                const requestBody: Record<string, unknown> = {
                    slug: validValues.slug.trim(),
                    status: finalStatus,
                    publishedAt: finalPublishedAt,
                    blueprint: validValues.blueprint || entry.blueprint,
                    site: validValues.site || entry.site,
                    originId: validValues.originId,
                    data: validValues.data,
                    bodyMarkdown: validValues.bodyMarkdown,
                    expectedEtag: effectiveEtag ?? undefined,
                };
                if (extraPayload?.reviewerId !== undefined) {
                    requestBody.reviewerId = extraPayload.reviewerId;
                }
                if (extraPayload?.note !== undefined) {
                    requestBody.note = extraPayload.note;
                }

                const visitOptions = {
                    preserveScroll: true,
                    preserveState: true,
                    headers:
                        mode === 'edit' && effectiveEtag
                            ? { 'If-Match': `"${effectiveEtag}"` }
                            : undefined,
                    onSuccess: () => {
                        form.reset(submittedValues, { keepErrors: false, keepDirty: false });
                        setActiveAutosave(null);
                        setPendingAutosaveBanner(null);
                        setConflictModalOpen(false);
                        setConflictDrawerOpen(false);
                        setConflictState(null);
                        setRevisionCount((c) => c + 1);
                        finish(true);
                    },
                    onError: (errors: Record<string, string>) => {
                        const { firstErrorPath, count } = applyServerErrorsToForm(
                            errors,
                            form.setError,
                        );
                        const workflowOnlyError =
                            errors.reviewerId || errors.note || errors.publishAt;
                        if (
                            workflowOnlyError &&
                            count === 1 &&
                            (firstErrorPath === 'reviewerId' ||
                                firstErrorPath === 'note' ||
                                firstErrorPath === 'publishAt')
                        ) {
                            toast.error(workflowOnlyError);
                        } else {
                            notifyValidationErrors(firstErrorPath, Math.max(1, count));
                        }
                        finish(false);
                    },
                    onHttpException: (response: { status?: number; data?: unknown }) => {
                        if (response?.status === 409) {
                            const parsed = extractConflictPayload(response.data, submittedValues);
                            if (parsed) {
                                setConflictState(parsed);
                                setConflictDrawerOpen(false);
                                setConflictModalOpen(true);
                                finish(false);
                                return false;
                            }
                        }
                        return undefined;
                    },
                    onFinish: () => {
                        savingRef.current = false;
                        setSaving(false);
                        isOwnSaveVisitRef.current = false;
                        finish(false);
                    },
                };

                const payload = requestBody as unknown as Parameters<typeof router.post>[1];
                if (mode === 'create') {
                    router.post(submitUrl, payload, visitOptions);
                } else {
                    router.put(submitUrl, payload, visitOptions);
                }
            });
        },
        [
            abortAllPrecognitionRequests,
            currentEtag,
            entry.blueprint,
            entry.site,
            form,
            mode,
            notifyValidationErrors,
            saving,
            submitUrl,
        ],
    );

    const submitEntry = React.useCallback(
        (
            overrideStatus?: string,
            extraPayload?: {
                publishedAt?: string | null;
                reviewerId?: number | null;
                note?: string;
            },
        ): Promise<boolean> => {
            if (saving) return Promise.resolve(false);
            abortAllPrecognitionRequests();
            if (typeof window !== 'undefined') {
                window.dispatchEvent(new CustomEvent('stoke:flush-editors'));
            }

            return new Promise<boolean>((resolve) => {
                // Cancel any pending background auto-save before an explicit save hits disk.
                autosaveAbortRef.current?.abort();
                autosaveSeqRef.current += 1;

                void form.handleSubmit(
                    (validValues) => {
                        void submitEntryValues(
                            validValues,
                            overrideStatus,
                            undefined,
                            extraPayload,
                        ).then(resolve);
                    },
                    (clientErrors) => {
                        const flat = flattenFormErrors(clientErrors);
                        notifyValidationErrors(flat[0]?.path ?? null, Math.max(1, flat.length));
                        resolve(false);
                    },
                )();
            });
        },
        [abortAllPrecognitionRequests, form, notifyValidationErrors, saving, submitEntryValues],
    );

    // T5.3 Conflict Resolution actions (`frame:5gdd8s0umz` & `frame:o2iajxn4qe`).
    const handleConflictReloadLatest = React.useCallback(() => {
        if (!conflictState) return;
        const { latest } = conflictState;
        autosaveAbortRef.current?.abort();
        autosaveSeqRef.current += 1;
        form.reset(
            {
                slug: latest.slug,
                status: latest.status,
                publishedAt: latest.publishedAt ?? null,
                blueprint: form.getValues('blueprint') || entry.blueprint,
                site: entry.site,
                originId: entry.originId ?? null,
                data: { ...(latest.data ?? {}) },
                bodyMarkdown: latest.bodyMarkdown ?? '',
            },
            { keepErrors: false, keepDirty: false },
        );
        setCurrentEtag(latest.etag);
        if (latest.hydratedRelations) {
            setEntriesByRef(latest.hydratedRelations.entries ?? {});
            setTermsByRef(latest.hydratedRelations.terms ?? {});
            setAssetsByPath(latest.hydratedRelations.assets ?? {});
        }
        setConflictModalOpen(false);
        setConflictDrawerOpen(false);
        setConflictState(null);
        toast('Reloaded latest version from disk.');
        isOwnSaveVisitRef.current = true;
        router.reload({
            only: [
                'entry',
                'locales',
                'revisionCount',
                'provisionalAutosave',
                'hydratedRelations',
                'activeSchedule',
                'activeReview',
                'latestFeedbackReview',
                'localization',
            ],
            onFinish: () => {
                isOwnSaveVisitRef.current = false;
            },
        });
    }, [conflictState, entry.blueprint, entry.originId, entry.site, form]);

    const handleConflictReloadAndReview = React.useCallback(() => {
        if (!conflictState) return;
        setConflictModalOpen(false);
        setConflictDrawerReadOnly(false);
        setConflictDrawerOpen(true);
    }, [conflictState]);

    const handleConflictViewDiff = React.useCallback(() => {
        if (!conflictState) return;
        setConflictModalOpen(false);
        setConflictDrawerReadOnly(true);
        setConflictDrawerOpen(true);
    }, [conflictState]);

    const handleConflictOverwrite = React.useCallback(() => {
        if (!conflictState || saving) return;
        void submitEntryValues(
            conflictState.localValues,
            conflictState.localValues.status,
            conflictState.latest.etag,
        );
    }, [conflictState, saving, submitEntryValues]);

    const handleConflictSaveMerged = React.useCallback(
        (mergedValues: EntryFormValues, latestEtag: string) => {
            if (saving) return;
            void submitEntryValues(mergedValues, mergedValues.status, latestEtag);
        },
        [saving, submitEntryValues],
    );

    // T5.4 Durable Editorial & Scheduled Publishing Workflow helpers.
    const reloadEntryWorkflowProps = React.useCallback(() => {
        isOwnSaveVisitRef.current = true;
        router.reload({
            only: [
                'entry',
                'locales',
                'revisionCount',
                'provisionalAutosave',
                'hydratedRelations',
                'activeSchedule',
                'activeReview',
                'latestFeedbackReview',
                'reviewers',
                'localization',
                'aiPendingCount',
            ],
            onFinish: () => {
                isOwnSaveVisitRef.current = false;
            },
        });
    }, []);

    const executeWorkflowTransition = React.useCallback(
        async (
            endpointSuffix: 'publish' | 'schedule' | 'draft' | 'submit-review',
            extraBody: Record<string, unknown> = {},
            fallbackStatus?: string,
        ): Promise<boolean> => {
            if (workflowBusy || saving) return false;
            abortAllPrecognitionRequests();
            if (mode === 'create' || !entry.id) {
                const createExtra: {
                    publishedAt?: string | null;
                    reviewerId?: number | null;
                    note?: string;
                } = {};
                if (endpointSuffix === 'schedule' && typeof extraBody.publishAt === 'string') {
                    createExtra.publishedAt = extraBody.publishAt;
                }
                if (endpointSuffix === 'submit-review') {
                    if (
                        typeof extraBody.reviewerId === 'number' ||
                        extraBody.reviewerId === null
                    ) {
                        createExtra.reviewerId = extraBody.reviewerId;
                    }
                    if (typeof extraBody.note === 'string' && extraBody.note.trim()) {
                        createExtra.note = extraBody.note.trim();
                    }
                }
                return submitEntry(fallbackStatus, createExtra);
            }
            if (typeof window !== 'undefined') {
                window.dispatchEvent(new CustomEvent('stoke:flush-editors'));
            }
            autosaveAbortRef.current?.abort();
            autosaveSeqRef.current += 1;

            const currentValues = form.getValues();
            workflowBusyRef.current = true;
            setWorkflowBusy(true);
            try {
                const headers: Record<string, string> = {
                    ...buildJsonHeaders(),
                    ...(currentEtag ? { 'If-Match': `"${currentEtag}"` } : {}),
                };
                const url = `${cpPrefix}/collections/${encodeURIComponent(collection.handle)}/entries/${encodeURIComponent(entry.id)}/${endpointSuffix}`;
                const response = await cpFetch(url, {
                    method: 'POST',
                    credentials: 'same-origin',
                    headers,
                    body: JSON.stringify({
                        slug: currentValues.slug.trim(),
                        publishedAt: currentValues.publishedAt,
                        data: currentValues.data,
                        bodyMarkdown: currentValues.bodyMarkdown,
                        expectedEtag: currentEtag ?? undefined,
                        ...extraBody,
                    }),
                }, { cpPrefix });
                const payload = (await response.json().catch(() => ({}))) as Record<
                    string,
                    unknown
                >;

                if (response.status === 409) {
                    const parsed = extractConflictPayload(payload, currentValues);
                    if (parsed) {
                        setPublishPopoverOpen(false);
                        setConflictState(parsed);
                        setConflictDrawerOpen(false);
                        setConflictModalOpen(true);
                        return false;
                    }
                    toast.error(
                        typeof payload.message === 'string'
                            ? payload.message
                            : 'Entry could not be updated due to a conflict.',
                    );
                    return false;
                }

                if (response.status === 422) {
                    const errs =
                        payload.errors && typeof payload.errors === 'object'
                            ? (payload.errors as Record<string, string>)
                            : {};
                    const { firstErrorPath, count } = applyServerErrorsToForm(
                        errs,
                        form.setError,
                    );
                    if (count > 0) {
                        notifyValidationErrors(firstErrorPath, count);
                    } else {
                        toast.error(
                            typeof payload.message === 'string'
                                ? payload.message
                                : 'Please fix the highlighted fields before continuing.',
                        );
                    }
                    return false;
                }

                if (!response.ok) {
                    toast.error(
                        typeof payload.message === 'string'
                            ? payload.message
                            : `Unable to complete action (HTTP ${response.status}).`,
                    );
                    return false;
                }

                const nextStatus =
                    typeof payload.status === 'string'
                        ? payload.status
                        : fallbackStatus ?? currentValues.status;
                const nextPublishedAt =
                    typeof payload.publishedAt === 'string'
                        ? payload.publishedAt
                        : payload.publishedAt === null
                          ? null
                          : currentValues.publishedAt;
                if (typeof payload.etag === 'string') {
                    setCurrentEtag(payload.etag);
                }
                form.reset(
                    {
                        ...currentValues,
                        status: nextStatus,
                        publishedAt: nextPublishedAt,
                    },
                    { keepErrors: false, keepDirty: false },
                );
                setActiveAutosave(null);
                setPendingAutosaveBanner(null);
                setPublishPopoverOpen(false);
                if (typeof payload.message === 'string' && payload.message.trim()) {
                    toast.success(payload.message);
                }
                reloadEntryWorkflowProps();
                return true;
            } catch {
                toast.error('Network error while updating publishing workflow.');
                return false;
            } finally {
                workflowBusyRef.current = false;
                setWorkflowBusy(false);
            }
        },
        [
            abortAllPrecognitionRequests,
            collection.handle,
            cpPrefix,
            currentEtag,
            entry.id,
            form,
            mode,
            notifyValidationErrors,
            reloadEntryWorkflowProps,
            saving,
            submitEntry,
            workflowBusy,
        ],
    );

    const handleReviewDecision = React.useCallback(
        async (decision: 'approve' | 'request_changes', feedback?: string) => {
            const activeReview = props.activeReview;
            if (!activeReview || workflowBusy) return;
            setWorkflowBusy(true);
            try {
                const response = await cpFetch(
                    `${cpPrefix}/reviews/${encodeURIComponent(String(activeReview.id))}/decide`,
                    {
                        method: 'POST',
                        credentials: 'same-origin',
                        headers: buildJsonHeaders(),
                        body: JSON.stringify({
                            decision,
                            feedback: feedback?.trim() || undefined,
                        }),
                    },
                    { cpPrefix },
                );
                const payload = (await response.json().catch(() => ({}))) as Record<
                    string,
                    unknown
                >;
                if (!response.ok) {
                    toast.error(
                        typeof payload.message === 'string'
                            ? payload.message
                            : `Unable to submit review decision (HTTP ${response.status}).`,
                    );
                    return;
                }
                if (typeof payload.etag === 'string') {
                    setCurrentEtag(payload.etag);
                }
                const resolvedEntryStatus =
                    typeof payload.entryStatus === 'string'
                        ? payload.entryStatus
                        : typeof payload.status === 'string'
                          ? payload.status
                          : null;
                if (resolvedEntryStatus) {
                    form.setValue('status', resolvedEntryStatus, { shouldDirty: false });
                }
                toast.success(
                    typeof payload.message === 'string'
                        ? payload.message
                        : decision === 'approve'
                          ? 'Entry approved and published.'
                          : 'Changes requested and sent back to Draft.',
                );
                reloadEntryWorkflowProps();
            } catch {
                toast.error('Network error while recording review decision.');
            } finally {
                setWorkflowBusy(false);
            }
        },
        [cpPrefix, form, props.activeReview, reloadEntryWorkflowProps, workflowBusy],
    );

    const captureEntryViewport = React.useCallback(
        (target: { entryId?: string | null; site?: string | null } = {}) => {
            if (!clusterRootId) return;
            saveEntryViewportSnapshot({
                collection: collection.handle,
                clusterRootId,
                targetEntryId: target.entryId ?? null,
                targetSite: target.site ?? null,
                activeTab,
                canvasScrollTop: canvasRef.current?.scrollTop ?? 0,
                canvasScrollLeft: canvasRef.current?.scrollLeft ?? 0,
                inspectorScrollTop: inspectorRef.current?.scrollTop ?? 0,
                splitDetailsScrollTop: splitDetailsScrollRef.current?.scrollTop ?? 0,
                windowScrollX: typeof window !== 'undefined' ? window.scrollX : 0,
                windowScrollY: typeof window !== 'undefined' ? window.scrollY : 0,
                splitPreviewOpen,
                splitDetailsOpen,
                focusMode,
            });
        },
        [activeTab, clusterRootId, collection.handle, focusMode, splitDetailsOpen, splitPreviewOpen],
    );

    const navigateToLocale = React.useCallback(
        (locale: EntryLocale) => {
            if (!locale.editUrl || locale.isCurrent) return;
            captureEntryViewport({ entryId: locale.entryId, site: locale.site });
            router.visit(locale.editUrl, { preserveScroll: true });
        },
        [captureEntryViewport],
    );

    const handleBeforeNavigateLocale = React.useCallback(
        (locale: EntryLocale) => {
            captureEntryViewport({ entryId: locale.entryId, site: locale.site });
        },
        [captureEntryViewport],
    );

    // T5.8 Multi-Site Localization creation & translation review handlers.
    const handleLocalizeSite = React.useCallback(
        async (targetSite: string) => {
            if (!entry.id || localizingSite) return;
            setLocalizingSite(targetSite);
            try {
                const response = await cpFetch(
                    `${cpPrefix}/entries/${encodeURIComponent(entry.id)}/localize/${encodeURIComponent(targetSite)}`,
                    {
                        method: 'POST',
                        credentials: 'same-origin',
                        headers: buildJsonHeaders(),
                        body: JSON.stringify({}),
                    },
                    { cpPrefix },
                );
                const payload = (await response.json().catch(() => ({}))) as Record<
                    string,
                    unknown
                >;

                const existingUrl =
                    typeof payload.editUrl === 'string'
                        ? payload.editUrl
                        : typeof payload.existingEditUrl === 'string'
                          ? payload.existingEditUrl
                          : null;
                if (response.status === 409 && existingUrl) {
                    toast(
                        typeof payload.message === 'string'
                            ? payload.message
                            : 'Localization already exists — opening it.',
                    );
                    const existingEntryId =
                        typeof payload.existingEntryId === 'string'
                            ? payload.existingEntryId
                            : typeof payload.id === 'string'
                              ? payload.id
                              : null;
                    captureEntryViewport({
                        entryId: existingEntryId,
                        site: targetSite,
                    });
                    router.visit(existingUrl, { preserveScroll: true });
                    return;
                }

                if (!response.ok) {
                    toast.error(
                        typeof payload.message === 'string'
                            ? payload.message
                            : `Unable to create localization (HTTP ${response.status}).`,
                    );
                    return;
                }

                toast.success(
                    typeof payload.message === 'string'
                        ? payload.message
                        : `Created ${targetSite.toUpperCase()} localization.`,
                );
                if (typeof payload.editUrl === 'string') {
                    captureEntryViewport({
                        entryId: typeof payload.id === 'string' ? payload.id : null,
                        site: targetSite,
                    });
                    router.visit(payload.editUrl, { preserveScroll: true });
                } else {
                    reloadEntryWorkflowProps();
                }
            } catch {
                toast.error('Network error while creating localization.');
            } finally {
                setLocalizingSite(null);
            }
        },
        [captureEntryViewport, cpPrefix, entry.id, localizingSite, reloadEntryWorkflowProps],
    );

    const handleSaveTranslationChanges = React.useCallback(
        async ({ editedFields, acknowledgedFields }: TranslationReviewSavePayload) => {
            if (!entry.id || savingTranslation) return;
            const editedEntries = Object.entries(editedFields);
            if (editedEntries.length === 0 && acknowledgedFields.length === 0) {
                setTranslationDrawerOpen(false);
                return;
            }

            setSavingTranslation(true);
            try {
                // 1. Apply any edited translation strings and save to disk first.
                if (editedEntries.length > 0) {
                    const currentValues = form.getValues();
                    const nextData: Record<string, unknown> = { ...(currentValues.data ?? {}) };
                    let nextBody = currentValues.bodyMarkdown ?? '';
                    for (const [handle, value] of editedEntries) {
                        if (handle === 'body_markdown') {
                            nextBody = value;
                        } else {
                            nextData[handle] = value;
                        }
                    }

                    const putRes = await cpFetch(submitUrl, {
                        method: 'PUT',
                        credentials: 'same-origin',
                        headers: {
                            ...buildJsonHeaders(),
                            ...(currentEtag ? { 'If-Match': `"${currentEtag}"` } : {}),
                        },
                        body: JSON.stringify({
                            slug: currentValues.slug.trim(),
                            status: currentValues.status,
                            publishedAt: currentValues.publishedAt,
                            blueprint: currentValues.blueprint || entry.blueprint,
                            site: currentValues.site || entry.site,
                            originId: currentValues.originId,
                            data: nextData,
                            bodyMarkdown: nextBody,
                            expectedEtag: currentEtag ?? undefined,
                        }),
                    }, { cpPrefix });

                    const putPayload = (await putRes.json().catch(() => ({}))) as Record<
                        string,
                        unknown
                    >;
                    if (putRes.status === 409) {
                        const parsed = extractConflictPayload(putPayload, {
                            ...currentValues,
                            data: nextData,
                            bodyMarkdown: nextBody,
                        });
                        if (parsed) {
                            setTranslationDrawerOpen(false);
                            setConflictState(parsed);
                            setConflictDrawerOpen(false);
                            setConflictModalOpen(true);
                            return;
                        }
                    }
                    if (!putRes.ok) {
                        toast.error(
                            typeof putPayload.message === 'string'
                                ? putPayload.message
                                : `Unable to save translation (HTTP ${putRes.status}).`,
                        );
                        return;
                    }

                    if (typeof putPayload.etag === 'string') {
                        setCurrentEtag(putPayload.etag);
                    }
                    form.reset(
                        {
                            ...currentValues,
                            data: nextData,
                            bodyMarkdown: nextBody,
                        },
                        { keepErrors: false, keepDirty: false },
                    );
                }

                // 2. Acknowledge explicitly checked outdated fields in SQL (without touching untouched ones).
                if (acknowledgedFields.length > 0) {
                    const ackRes = await cpFetch(
                        `${cpPrefix}/entries/${encodeURIComponent(entry.id)}/localization/acknowledge`,
                        {
                            method: 'POST',
                            credentials: 'same-origin',
                            headers: buildJsonHeaders(),
                            body: JSON.stringify({ fields: acknowledgedFields }),
                        },
                        { cpPrefix },
                    );
                    const ackPayload = (await ackRes.json().catch(() => ({}))) as Record<
                        string,
                        unknown
                    >;
                    if (!ackRes.ok) {
                        toast.error(
                            typeof ackPayload.message === 'string'
                                ? ackPayload.message
                                : `Unable to mark fields up to date (HTTP ${ackRes.status}).`,
                        );
                        return;
                    }
                }

                setTranslationDrawerOpen(false);
                toast.success(
                    acknowledgedFields.length > 0
                        ? `Saved translation and marked ${acknowledgedFields.length} ${acknowledgedFields.length === 1 ? 'field' : 'fields'} up to date.`
                        : 'Saved translation updates.',
                );
                reloadEntryWorkflowProps();
            } catch {
                toast.error('Network error while saving translation.');
            } finally {
                setSavingTranslation(false);
            }
        },
        [
            cpPrefix,
            currentEtag,
            entry.blueprint,
            entry.id,
            entry.site,
            form,
            reloadEntryWorkflowProps,
            savingTranslation,
            submitUrl,
        ],
    );

    const handleSelectTopBarSite = React.useCallback(
        (site: SharedSite, matchedLocale?: EntryLocale) => {
            if (matchedLocale?.editUrl && !matchedLocale.isCurrent) {
                navigateToLocale(matchedLocale);
                return;
            }
            if (site.handle === activeSite?.handle) {
                return;
            }
            captureEntryViewport({ entryId: entry.id ?? null, site: entry.site });
            router.post(
                `${cpPrefix}/sites/switch`,
                { site: site.handle },
                { preserveScroll: true, preserveState: false },
            );
        },
        [activeSite?.handle, captureEntryViewport, cpPrefix, entry.id, entry.site, navigateToLocale],
    );

    // Register main Entry Editor save scope at priority 0 (`R4.1 §5.4` — Slideouts override at `10 + depth`).
    useSaveScope({
        scopeId: 'entry-editor-main',
        priority: 0,
        isDirty,
        isSaving: saving,
        enabled: collection.permissions.canEdit || collection.permissions.canCreate,
        onSave: () => {
            void submitEntry();
        },
    });

    const canWrite =
        mode === 'create' ? collection.permissions.canCreate : collection.permissions.canEdit;

    const handleCopyTranslateMcpPrompt = React.useCallback(async () => {
        if (!entry.id) return;
        const missingTargetSites = locales
            .filter((loc) => !loc.entryId)
            .map((loc) => loc.site);
        const originLoc = locales.find((loc) => loc.isOrigin);
        const prompt = buildTranslateLocalesMcpPrompt({
            brandName: page.props.brand?.name || activeSite?.name,
            siteUrl: resolveSiteDisplayUrl(activeSite),
            entryId: originLoc?.entryId ?? entry.id,
            collection: collection.handle,
            sourceSite: originLoc?.entryId ? originLoc.site : entry.site,
            targetSites: missingTargetSites,
        });
        const copied = await copyTextToClipboard(prompt);
        if (copied) {
            toast.success('Copied translation MCP prompt to clipboard.');
        } else {
            toast.error('Could not copy MCP prompt.');
        }
    }, [activeSite, collection.handle, entry.id, entry.site, locales, page.props.brand?.name]);

    const handleCopySeoMcpPrompt = React.useCallback(async () => {
        if (!entry.id) return;
        const prompt = buildFillSeoMcpPrompt({
            brandName: page.props.brand?.name || activeSite?.name,
            siteUrl: resolveSiteDisplayUrl(activeSite),
            entryId: entry.id,
            collection: collection.handle,
            site: entry.site,
        });
        const copied = await copyTextToClipboard(prompt);
        if (copied) {
            toast.success('Copied SEO MCP prompt to clipboard.');
        } else {
            toast.error('Could not copy MCP prompt.');
        }
    }, [activeSite, collection.handle, entry.id, entry.site, page.props.brand?.name]);

    const nonLocalizableHandlesSet = React.useMemo(() => {
        if (!props.localization?.isLocalized) {
            return new Set<string>();
        }
        const set = new Set<string>(props.localization.nonLocalizableFields ?? []);
        for (const field of allFields) {
            if (field.localizable === false && field.handle !== 'slug') {
                set.add(field.handle);
            }
        }
        return set;
    }, [allFields, props.localization]);

    const {
        fillingSeo,
        draftingMissingLocales,
        checkingReadiness,
        readinessData,
        taxonomySuggestions,
        readinessError,
        externalAiUpdateBanner,
        dismissExternalAiUpdateBanner,
        assignedTermValues,
        handleFillSeoMetadata,
        handleCheckEditorialReadiness,
        handleDraftMissingLocales,
        handleAddSuggestedTerm,
        handleAiEntryMutated,
    } = useEntryAiActions({
        cpPrefix,
        collectionHandle: collection.handle,
        collectionIndexUrl: collection.indexUrl,
        entryId: entry.id,
        entrySite: entry.site,
        entrySlug: entry.slug,
        canWrite,
        isDirty,
        aiTextReady,
        aiClassifyReady,
        allFields,
        locales,
        nonLocalizableHandles: nonLocalizableHandlesSet,
        watchedData,
        form,
        isOwnSaveVisitRef,
        bypassLeaveGuardRef,
        reloadEntryWorkflowProps,
        setTermsByRef,
    });

    const aiStudioOpen = React.useMemo(
        () => slideoutLayers.some((layer) => layer.id === 'ai-studio-drawer'),
        [slideoutLayers],
    );

    const liveAiStudioSnapshot = React.useMemo<AiStudioLiveSnapshot>(
        () => ({
            cpPrefix,
            site: entry.site,
            modelTier: aiConfig?.modelTier ?? 'balanced',
            draftOnlyPolicy: aiConfig?.draftOnlyPolicy ?? true,
            entryContext: {
                entryId: entry.id,
                collection: collection.handle,
                collectionTitle: collection.title,
                site: entry.site,
                title: pageHeadingTitle,
                slug: watchedSlug || entry.slug,
                currentData: watchedData,
                bodyMarkdown: watchedBodyMarkdown,
            },
            onEntryMutated: handleAiEntryMutated,
        }),
        [
            aiConfig?.draftOnlyPolicy,
            aiConfig?.modelTier,
            collection.handle,
            collection.title,
            cpPrefix,
            entry.id,
            entry.site,
            entry.slug,
            handleAiEntryMutated,
            pageHeadingTitle,
            watchedBodyMarkdown,
            watchedData,
            watchedSlug,
        ],
    );

    const [aiStudioStore] = React.useState<AiStudioLiveStore>(() =>
        createAiStudioLiveStore(liveAiStudioSnapshot),
    );

    React.useEffect(() => {
        aiStudioStore.update(liveAiStudioSnapshot);
    }, [aiStudioStore, liveAiStudioSnapshot]);

    const toggleAiStudio = React.useCallback(() => {
        if (!aiTextReady) return;
        if (slideoutLayers.some((layer) => layer.id === 'ai-studio-drawer')) {
            requestCloseSlideout('ai-studio-drawer');
            return;
        }
        aiStudioStore.update(liveAiStudioSnapshot);
        openCustomSlideout({
            id: 'ai-studio-drawer',
            title: 'AI Studio',
            subtitle: pageHeadingTitle,
            widthClass: 'max-w-[480px]',
            hideDefaultHeader: true,
            hideTrail: true,
            renderContent: ({ close }) => (
                <LiveAiStudioDrawerBody store={aiStudioStore} onClose={close} />
            ),
        });
    }, [
        aiStudioStore,
        aiTextReady,
        liveAiStudioSnapshot,
        openCustomSlideout,
        pageHeadingTitle,
        requestCloseSlideout,
        slideoutLayers,
    ]);

    // Global editor hotkeys (`Cmd+\` Inspector, `Cmd+.` Focus Mode, `Cmd+Shift+P` Split Live Preview, `Cmd+J` AI Studio).
    useHotkeys({
        onToggleInspector: toggleInspector,
        onToggleFocusMode: toggleFocusMode,
        onTogglePreview: toggleSplitPreview,
        onToggleAiStudio: aiTextReady ? toggleAiStudio : undefined,
    });

    // Debounced 30s Provisional Draft Auto-Save (`T5.5` — writes strictly to SQL, never disk).
    const autosaveDraftSnapshot = React.useMemo(
        () =>
            JSON.stringify({
                slug: watchedSlug,
                status: watchedStatus,
                publishedAt: watchedPublishedAt ?? null,
                blueprint: watchedBlueprint,
                data: watchedData,
                bodyMarkdown: watchedBodyMarkdown,
            }),
        [
            watchedBlueprint,
            watchedBodyMarkdown,
            watchedData,
            watchedPublishedAt,
            watchedSlug,
            watchedStatus,
        ],
    );

    const canWriteAutosave =
        mode === 'edit' && Boolean(entry.id) && collection.permissions.canEdit;

    React.useEffect(() => {
        if (!canWriteAutosave || !entry.id || !isDirty || saving) {
            return undefined;
        }
        const entryIdForSave = entry.id;
        const baseEtagForSave = entry.etag ?? null;
        const timer = window.setTimeout(() => {
            autosaveAbortRef.current?.abort();
            const controller = new AbortController();
            autosaveAbortRef.current = controller;
            const seq = ++autosaveSeqRef.current;

            const currentValues = form.getValues();
            void cpFetch(
                `${cpPrefix}/entries/${encodeURIComponent(entryIdForSave)}/autosave`,
                {
                    method: 'PUT',
                    credentials: 'same-origin',
                    headers: buildJsonHeaders(),
                    body: JSON.stringify({
                        slug: currentValues.slug.trim(),
                        status: currentValues.status,
                        publishedAt: currentValues.publishedAt,
                        blueprint: currentValues.blueprint || entry.blueprint,
                        data: currentValues.data,
                        bodyMarkdown: currentValues.bodyMarkdown,
                        baseEtag: baseEtagForSave,
                    }),
                    signal: controller.signal,
                },
                { cpPrefix, notifyOnFailure: false },
            )
                .then((res) => (res.ok ? res.json() : null))
                .then((payload: { autosave?: ProvisionalAutosave | null } | null) => {
                    if (seq !== autosaveSeqRef.current || controller.signal.aborted) return;
                    if (payload?.autosave) {
                        setActiveAutosave(payload.autosave);
                    }
                })
                .catch(() => {
                    // Provisional auto-save is best-effort and retries on subsequent edits.
                });
        }, AUTOSAVE_DEBOUNCE_MS);

        return () => window.clearTimeout(timer);
    }, [
        autosaveDraftSnapshot,
        canWriteAutosave,
        cpPrefix,
        entry.blueprint,
        entry.etag,
        entry.id,
        form,
        isDirty,
        saving,
    ]);

    const handleResumeAutosave = React.useCallback(
        (autosave: ProvisionalAutosave) => {
            const nextStatus = form.getValues('status') || entry.status;
            // Reset to the persisted defaultValues first (clearing any partial in-session edits
            // and errors while keeping the disk baseline intact), then apply the provisional draft
            // via `setValue(..., { shouldDirty: true })` so `isDirty` and `dirtyFields` reflect
            // every change between the resumed draft and disk.
            form.reset(undefined, {
                keepDefaultValues: true,
                keepErrors: false,
                keepDirty: false,
            });
            form.setValue('slug', autosave.slug || entry.slug, { shouldDirty: true });
            form.setValue('status', nextStatus, { shouldDirty: true });
            form.setValue('publishedAt', autosave.publishedAt ?? entry.publishedAt ?? null, {
                shouldDirty: true,
            });
            form.setValue('blueprint', autosave.blueprint || entry.blueprint, { shouldDirty: true });
            form.setValue('data', { ...(autosave.data ?? {}) }, { shouldDirty: true });
            form.setValue('bodyMarkdown', autosave.bodyMarkdown ?? '', { shouldDirty: true });
            setPendingAutosaveBanner(null);
            toast('Resumed provisional auto-saved draft.');
        },
        [entry.blueprint, entry.publishedAt, entry.slug, entry.status, form],
    );

    const handleDiscardAutosave = React.useCallback(async () => {
        if (!entry.id || discardingAutosave) return;
        setDiscardingAutosave(true);
        autosaveAbortRef.current?.abort();
        autosaveSeqRef.current += 1;
        try {
            const res = await cpFetch(
                `${cpPrefix}/entries/${encodeURIComponent(entry.id)}/autosave`,
                {
                    method: 'DELETE',
                    credentials: 'same-origin',
                    headers: {
                        Accept: 'application/json',
                        'X-Requested-With': 'XMLHttpRequest',
                        ...buildCsrfHeaders(),
                    },
                },
                { cpPrefix },
            );
            if (!res.ok) {
                throw new Error(`HTTP ${res.status}`);
            }
            setActiveAutosave(null);
            setPendingAutosaveBanner(null);
            toast('Provisional auto-save discarded.');
        } catch {
            toast.error('Unable to discard provisional auto-save.');
        } finally {
            setDiscardingAutosave(false);
        }
    }, [cpPrefix, discardingAutosave, entry.id]);

    const handleRevisionRestored = React.useCallback(
        (restored: RestoredEntryPayload) => {
            autosaveAbortRef.current?.abort();
            autosaveSeqRef.current += 1;
            setActiveAutosave(null);
            setPendingAutosaveBanner(null);
            setRevisionCount(restored.newRevisionNumber);
            form.reset(
                {
                    slug: entry.slug,
                    status: restored.status,
                    publishedAt: restored.publishedAt ?? entry.publishedAt ?? null,
                    blueprint: entry.blueprint,
                    site: entry.site,
                    originId: entry.originId ?? null,
                    data: { ...(restored.data ?? {}) },
                    bodyMarkdown: restored.bodyMarkdown ?? '',
                },
                { keepErrors: false, keepDirty: false },
            );
            isOwnSaveVisitRef.current = true;
            router.reload({
                only: ['entry', 'revisionCount', 'provisionalAutosave', 'hydratedRelations'],
                onFinish: () => {
                    isOwnSaveVisitRef.current = false;
                },
            });
        },
        [entry.blueprint, entry.originId, entry.publishedAt, entry.site, entry.slug, form],
    );

    // Dual Unsaved-Changes Guard (`beforeunload` + Inertia `router.on('before')`, `frame:mi2f83c8z3`).
    const hasUnsaved = isDirty || hasDirtySlideouts;

    React.useEffect(() => {
        const onBeforeUnload = (event: BeforeUnloadEvent) => {
            if (!hasUnsaved || isOwnSaveVisitRef.current || bypassLeaveGuardRef.current) {
                return;
            }
            event.preventDefault();
            event.returnValue = '';
        };
        window.addEventListener('beforeunload', onBeforeUnload);
        return () => window.removeEventListener('beforeunload', onBeforeUnload);
    }, [hasUnsaved]);

    React.useEffect(() => {
        const removeListener = router.on('before', (event) => {
            if (
                !hasUnsaved ||
                isOwnSaveVisitRef.current ||
                bypassLeaveGuardRef.current ||
                event.detail.visit.prefetch
            ) {
                return;
            }
            event.preventDefault();
            setPendingNavigationVisit(capturePendingInertiaVisit(event.detail.visit));
        });
        return () => removeListener();
    }, [hasUnsaved]);

    const handleDiscardAndLeave = () => {
        const pending = pendingNavigationVisit;
        setPendingNavigationVisit(null);
        if (!pending) return;
        bypassLeaveGuardRef.current = true;
        replayPendingInertiaVisit(pending, () => {
            bypassLeaveGuardRef.current = false;
        });
    };

    const handleSaveAndLeave = async () => {
        const pending = pendingNavigationVisit;
        if (!pending) return;
        setSavingAndLeaving(true);
        try {
            const ok = await submitEntry();
            if (ok) {
                setPendingNavigationVisit(null);
                bypassLeaveGuardRef.current = true;
                replayPendingInertiaVisit(pending, () => {
                    bypassLeaveGuardRef.current = false;
                });
            } else {
                setPendingNavigationVisit(null);
                clearEntryViewportSnapshot();
            }
        } finally {
            setSavingAndLeaving(false);
        }
    };

    const handleDiscardChanges = () => {
        form.reset(buildInitialFormValues(props), { keepErrors: false, keepDirty: false });
        toast('Unsaved changes discarded.');
    };

    const handleDeleteEntry = () => {
        if (!deleteUrl || deleting) return;
        setDeleting(true);
        isOwnSaveVisitRef.current = true;
        router.delete(deleteUrl, {
            data: entry.backlinks.length > 0 ? { force: true } : undefined,
            onError: () => {
                toast.error('Unable to delete this entry.');
            },
            onFinish: () => {
                setDeleting(false);
                isOwnSaveVisitRef.current = false;
                setDeleteDialogOpen(false);
            },
        });
    };

    const localizationFieldMeta = React.useMemo<FieldLocalizationRenderMeta | null>(() => {
        if (!props.localization?.isLocalized) return null;
        const outdatedHandles = new Set(
            (props.localization.outdatedFields ?? []).map((f) => f.handle),
        );
        const nonLocalizableHandles = new Set<string>(
            props.localization.nonLocalizableFields ?? [],
        );
        for (const field of allFields) {
            if (field.localizable === false && field.handle !== 'slug') {
                nonLocalizableHandles.add(field.handle);
            }
        }
        return {
            isLocalized: true,
            originCode: props.localization.originCode ?? 'EN',
            outdatedHandles,
            nonLocalizableHandles,
        };
    }, [allFields, props.localization]);

    const fieldContext = React.useMemo<FieldRenderContext>(
        () => ({
            site: entry.site,
            collectionHandle: collection.handle,
            collectionTitle: collection.title,
            routePattern: collection.route,
            parentUri: entry.parentUri ?? null,
            entryId: entry.id ?? null,
            publishedAt: watchedPublishedAt ?? null,
            colorPresets,
            localization: localizationFieldMeta,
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
                    parentTitle: collection.title,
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
                        setPreviewRefreshTick((tick) => tick + 1);
                    },
                });
            },
        }),
        [
            assetsByPath,
            collection.handle,
            collection.route,
            collection.title,
            colorPresets,
            entriesByRef,
            entry.id,
            entry.parentUri,
            entry.site,
            localizationFieldMeta,
            openEntrySlideout,
            termsByRef,
            watchedPublishedAt,
        ],
    );

    // Preview pill block quick actions (`↑`, `↓`, `EyeOff`) wired to both Replicator & TipTap/Aesop.
    const handlePreviewBlockAction = React.useCallback(
        (resolved: ResolvedPreviewBlock, action: BlockQuickAction) => {
            if (!canWrite || saving) return;

            const hostKey = `${resolved.kind}:${resolved.rhfFieldPath}`;
            const mountedHost = blockHostsRef.current.get(hostKey);
            let handled = false;

            if (mountedHost) {
                if (action === 'move-up') {
                    handled = mountedHost.moveBlock?.(resolved.blockId, 'up') ?? false;
                } else if (action === 'move-down') {
                    handled = mountedHost.moveBlock?.(resolved.blockId, 'down') ?? false;
                } else if (action === 'hide') {
                    handled = mountedHost.hideBlock?.(resolved.blockId) ?? false;
                }
            }

            if (!handled) {
                const rhfPath = resolved.rhfFieldPath as Path<EntryFormValues>;
                const currentVal = form.getValues(rhfPath);
                if (Array.isArray(currentVal)) {
                    const liveIndex = currentVal.findIndex(
                        (item) =>
                            item &&
                            typeof item === 'object' &&
                            (item as { id?: unknown }).id === resolved.blockId,
                    );
                    const nextVal = applyBlockActionToList(
                        currentVal as Array<{ id?: string; enabled?: boolean }>,
                        liveIndex >= 0 ? liveIndex : resolved.index,
                        action,
                    );
                    if (nextVal) {
                        form.setValue(rhfPath, nextVal as never, { shouldDirty: true });
                        handled = true;
                    }
                }
            }

            if (handled && action === 'hide') {
                setSelectedPreviewTarget(null);
                setPreviewSelectionOrigin(null);
                toast(`Hid ${resolved.blockTitle} block.`);
            }
        },
        [canWrite, form, saving],
    );
    const canPublish = collection.permissions.canPublish;
    const primaryActionLabel = canPublish ? 'Publish' : 'Save Draft';
    const primaryTargetStatus = canPublish ? 'published' : watchedStatus === 'published' ? 'draft' : watchedStatus;
    const activeReview = props.activeReview ?? null;
    const latestFeedbackReview = props.latestFeedbackReview ?? null;
    const activeSchedule = props.activeSchedule ?? null;
    const reviewers = props.reviewers ?? [];
    const showReviewerActionBar = Boolean(
        mode === 'edit' &&
            activeReview &&
            activeReview.status === 'in_review' &&
            activeReview.canDecide,
    );
    const allSites = page.props.sites ?? [];
    const showTopBarSiteSwitcher = allSites.length > 1 && Boolean(activeSite);
    const entrySiteObj = allSites.find((s) => s.handle === entry.site) ?? activeSite;
    const isLocalizedEntry = Boolean(props.localization?.isLocalized);

    const currentLocale: EntryLocale | undefined =
        locales.find((l) => l.isCurrent) ?? locales[0];
    const siblingLocales = locales.filter((l) => l.site !== currentLocale?.site);

    const excludeTitleHandles = React.useMemo(
        () => (promotedTitleField ? [promotedTitleField.handle] : []),
        [promotedTitleField],
    );
    const excludeTitleSet = React.useMemo(
        () => new Set(excludeTitleHandles),
        [excludeTitleHandles],
    );

    // Locale Switcher dropdown in right slot of horizontal Section Tabs bar when top-bar SiteSwitcher is absent.
    const localeSwitcher =
        !showTopBarSiteSwitcher && locales.length > 0 && currentLocale ? (
            <DropdownMenu>
                <DropdownMenuTrigger asChild>
                    <button
                        type="button"
                        aria-label={`Switch locale: ${currentLocale.name}`}
                        className="inline-flex h-8 items-center gap-1.5 rounded-md border border-border bg-surface px-2.5 text-xs transition-colors hover:bg-subtle cursor-pointer"
                    >
                        <Languages className="h-3.5 w-3.5 text-ink-muted" strokeWidth={1.75} aria-hidden="true" />
                        <span className="font-mono text-[11px] font-semibold text-ink">
                            {currentLocale.code}
                        </span>
                        <span className="font-medium text-ink">{currentLocale.name}</span>
                        {siblingLocales.length > 0 && (
                            <span className="hidden items-center gap-1 border-l border-border pl-1.5 font-mono text-[11px] text-ink-muted sm:inline-flex">
                                {siblingLocales.map((loc, idx) => (
                                    <React.Fragment key={loc.site}>
                                        {idx > 0 && <span>·</span>}
                                        <span>
                                            {loc.code}
                                            {!loc.entryId ? '—' : ''}
                                        </span>
                                    </React.Fragment>
                                ))}
                            </span>
                        )}
                        <ChevronDown className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />
                    </button>
                </DropdownMenuTrigger>
                <DropdownMenuContent align="end" className="w-60">
                    {locales.map((loc) => (
                        <DropdownMenuItem
                            key={loc.site}
                            disabled={loc.isCurrent || !loc.editUrl}
                            onSelect={() => {
                                if (loc.editUrl) {
                                    navigateToLocale(loc);
                                }
                            }}
                            className="flex items-center justify-between gap-2"
                        >
                            <div className="flex items-center gap-2 min-w-0">
                                <span className="rounded-sm border border-border bg-subtle px-1 py-0.5 font-mono text-[10px] font-semibold text-ink-secondary">
                                    {loc.code}
                                </span>
                                <span className="truncate text-[13px] font-medium text-ink">
                                    {loc.name}
                                </span>
                                {loc.isOrigin && (
                                    <span className="text-[11px] text-ink-muted">Origin</span>
                                )}
                            </div>
                            <span className="shrink-0 text-[11px] text-ink-muted">
                                {loc.status ? loc.status : 'Missing'}
                            </span>
                        </DropdownMenuItem>
                    ))}
                </DropdownMenuContent>
            </DropdownMenu>
        ) : null;

    // Shared Meta Inspector contents (rendered inside 336px desktop panel & `<1024px` bottom Sheet).
    const renderInspectorBody = (mobile: boolean) => (
        <div
            onBlurCapture={handleEditorBlurCapture}
            className="space-y-5 p-4 lg:p-5"
        >
            {/* Editorial Review Card (`T5.4`, `frame:gsalcuvja8`) */}
            {mode === 'edit' && activeReview?.status === 'in_review' && (
                <ReviewInspectorCard
                    review={activeReview}
                    onViewChanges={() => {
                        if (mobile) setMobileDetailsOpen(false);
                        setRevisionsOpen(true);
                    }}
                />
            )}

            {/* Reviewer Feedback Callout when changes were requested (`T5.4`) */}
            {mode === 'edit' &&
                watchedStatus === 'draft' &&
                latestFeedbackReview?.feedback && (
                    <div
                        data-testid="inspector-review-feedback"
                        className="space-y-1.5 rounded-md border border-warning-border bg-warning-soft p-3 text-xs"
                    >
                        <div className="flex items-center gap-1.5 font-medium text-draft">
                            <MessageSquare className="h-3.5 w-3.5 shrink-0" strokeWidth={1.75} aria-hidden="true" />
                            <span>
                                Changes requested
                                {latestFeedbackReview.reviewerName
                                    ? ` by ${latestFeedbackReview.reviewerName}`
                                    : ''}
                            </span>
                        </div>
                        <p className="leading-relaxed text-ink-secondary">
                            &ldquo;{latestFeedbackReview.feedback}&rdquo;
                        </p>
                    </div>
                )}

            {!mobile && (
                <div className="flex items-center justify-between">
                    <span className="text-[11px] font-medium uppercase tracking-[0.6px] text-ink-muted">
                        Entry
                    </span>
                    <button
                        type="button"
                        disabled={mode === 'create' || !entry.id}
                        onClick={() => setRevisionsOpen(true)}
                        className="inline-flex items-center gap-1.5 rounded-sm px-1.5 py-0.5 text-xs font-medium text-ink-secondary transition-colors hover:bg-subtle hover:text-ink disabled:cursor-not-allowed disabled:opacity-50 cursor-pointer"
                    >
                        <History className="h-3 w-3" strokeWidth={1.75} aria-hidden="true" />
                        <span>History</span>
                        {revisionCount > 0 && (
                            <span className="rounded-sm border border-border bg-subtle px-1 font-mono text-[10px] leading-4 text-ink-muted tabular-nums">
                                {revisionCount}
                            </span>
                        )}
                    </button>
                </div>
            )}

            {/* Slug (`SlugField` auto-sync on create, locked on edit) */}
            <Controller
                control={form.control}
                name="slug"
                render={({ field: rhfField }) => (
                    <SlugField
                        field={{
                            handle: 'slug',
                            display: 'Slug',
                            type: 'slug',
                            required: true,
                            config: {
                                from: promotedTitleField?.handle ?? 'title',
                                route: collection.route ?? undefined,
                            },
                        }}
                        name="slug"
                        id={mobile ? 'mobile-entry-slug' : 'entry-slug'}
                        value={rhfField.value}
                        onChange={(nextVal) => {
                            abortPrecognitionField('slug');
                            precognitionErrorFieldsRef.current.delete('slug');
                            form.clearErrors('slug');
                            rhfField.onChange(nextVal ?? '');
                        }}
                        onBlur={() => {
                            rhfField.onBlur();
                            void runPrecognitiveCheck(['slug']);
                        }}
                        error={getErrorMessageAtPath(form.formState.errors, 'slug')}
                        disabled={!canWrite || saving}
                        rootData={watchedData}
                        context={fieldContext}
                        initialLocked={mode === 'edit'}
                        lockedHint={
                            watchedStatus === 'in_review'
                                ? 'Locked after review'
                                : mode === 'edit'
                                  ? 'Locked'
                                  : undefined
                        }
                    />
                )}
            />

            {/* Status & Publish Date */}
            <div className={cn('grid gap-3', mobile ? 'grid-cols-1' : 'grid-cols-2')}>
                <div
                    data-field-path="status"
                    data-preview-linked={activeLinkedFieldPath === 'status' ? 'true' : undefined}
                    className={cn(
                        'min-w-0 space-y-1.5',
                        activeLinkedFieldPath === 'status' && 'stoke-linked-field',
                    )}
                >
                    <div className="flex items-center gap-1.5">
                        <FieldTypeIcon type="select" />
                        <Label htmlFor={mobile ? 'mobile-entry-status' : 'entry-status'}>
                            Status
                        </Label>
                    </div>
                    <Controller
                        control={form.control}
                        name="status"
                        render={({ field: rhfField }) => (
                            <Select
                                value={rhfField.value || 'draft'}
                                onValueChange={(next) => rhfField.onChange(next)}
                                disabled={
                                    !canWrite ||
                                    saving ||
                                    (!canPublish &&
                                        (entry.status === 'published' ||
                                            entry.status === 'scheduled'))
                                }
                            >
                                <SelectTrigger
                                    id={mobile ? 'mobile-entry-status' : 'entry-status'}
                                    aria-label="Entry status"
                                    className="px-2.5"
                                >
                                    <SelectValue>
                                        <StatusChip status={rhfField.value || 'draft'} />
                                    </SelectValue>
                                </SelectTrigger>
                                <SelectContent>
                                    {STATUS_OPTIONS.map((opt) => (
                                        <SelectItem
                                            key={opt.value}
                                            value={opt.value}
                                            disabled={
                                                !canPublish &&
                                                (opt.value === 'published' ||
                                                    opt.value === 'scheduled')
                                            }
                                        >
                                            <StatusChip status={opt.value} />
                                        </SelectItem>
                                    ))}
                                </SelectContent>
                            </Select>
                        )}
                    />
                </div>

                <div className="min-w-0">
                    <Controller
                        control={form.control}
                        name="publishedAt"
                        render={({ field: rhfField }) => (
                            <DateField
                                field={{
                                    handle: 'published_at',
                                    display: 'Publish date',
                                    type: 'date',
                                    required: false,
                                    config: { time_enabled: false },
                                }}
                                name="publishedAt"
                                id={mobile ? 'mobile-entry-published-at' : 'entry-published-at'}
                                value={rhfField.value}
                                onChange={(nextVal) => rhfField.onChange(nextVal ?? null)}
                                onBlur={rhfField.onBlur}
                                error={getErrorMessageAtPath(form.formState.errors, 'publishedAt')}
                                disabled={!canWrite || saving}
                                context={fieldContext}
                                compact={!mobile}
                            />
                        )}
                    />
                </div>
            </div>

            {/* Collapsible Editorial Readiness & Auto-Taxonomy Card (`R8.1` Wave 6, `frame:y09kmyp1b6`) */}
            {aiClassifyReady && mode === 'edit' && entry.id && (
                <EditorialReadinessCard
                    readiness={readinessData}
                    taxonomies={taxonomySuggestions}
                    assignedTermValues={assignedTermValues}
                    loading={checkingReadiness}
                    canCheck={!saving}
                    canEditTerms={canWrite && !saving}
                    errorMessage={readinessError}
                    onCheck={handleCheckEditorialReadiness}
                    onAddSuggestedTerm={handleAddSuggestedTerm}
                />
            )}

            {/* Multi-Site Localizations Panel (fixed sidebar position across origin & localized entries) */}
            {locales.length > 0 && (
                <LocalizationPanel
                    locales={locales}
                    localization={props.localization}
                    canLocalize={mode === 'edit' && Boolean(entry.id) && canWrite}
                    localizingSite={localizingSite}
                    onLocalizeSite={handleLocalizeSite}
                    onBeforeNavigateLocale={handleBeforeNavigateLocale}
                    onOpenReviewChanges={() => {
                        if (mobile) setMobileDetailsOpen(false);
                        setTranslationDrawerOpen(true);
                    }}
                    aiTranslateEnabled={aiTextReady}
                    draftOnlyPolicy={aiConfig?.draftOnlyPolicy ?? true}
                    draftingMissingLocales={draftingMissingLocales}
                    onDraftMissingLocales={handleDraftMissingLocales}
                    onCopyTranslateMcpPrompt={
                        mode === 'edit' && entry.id && canWrite
                            ? handleCopyTranslateMcpPrompt
                            : undefined
                    }
                />
            )}

            {/* Sidebar Blueprint Fields (e.g., Author ElementCard, Tags TermsRelationField, Sidebar SEO) */}
            {sidebarSections.length > 0 && (
                <BlueprintForm
                    blueprint={blueprint}
                    form={form}
                    context={fieldContext}
                    placement="sidebar"
                    idPrefix={mobile ? 'mobile-sidebar' : 'sidebar'}
                    disabled={!canWrite || saving}
                    renderSectionHeader={(section) =>
                        !mainSections.some(isSeoSection) &&
                        sectionHasSeoFields(section) &&
                        mode === 'edit' &&
                        entry.id &&
                        canWrite ? (
                            <div className="flex items-center justify-between gap-2 pb-1">
                                <span className="text-[11px] font-semibold uppercase tracking-[0.06em] text-ink-muted">
                                    SEO metadata
                                </span>
                                {aiTextReady ? (
                                    <Button
                                        type="button"
                                        variant="outline"
                                        size="sm"
                                        disabled={fillingSeo || saving}
                                        data-testid="ai-fill-seo-sidebar-btn"
                                        onClick={() => void handleFillSeoMetadata()}
                                        className="h-7 gap-1.5 px-2 text-[11.5px] font-medium"
                                    >
                                        {fillingSeo ? (
                                            <Loader2
                                                className="h-3 w-3 animate-spin text-ai"
                                                aria-hidden="true"
                                            />
                                        ) : (
                                            <AiIcon
                                                className="h-3 w-3 text-ai"
                                                strokeWidth={1.75}
                                                aria-hidden="true"
                                            />
                                        )}
                                        <span>{fillingSeo ? 'Filling…' : 'Fill SEO metadata'}</span>
                                    </Button>
                                ) : (
                                    <Button
                                        type="button"
                                        variant="outline"
                                        size="sm"
                                        disabled={saving}
                                        data-testid="copy-mcp-seo-prompt-btn"
                                        onClick={() => void handleCopySeoMcpPrompt()}
                                        className="h-7 gap-1.5 px-2 text-[11.5px] font-medium"
                                    >
                                        <AiIcon
                                            className="h-3 w-3 text-ai"
                                            strokeWidth={1.75}
                                            aria-hidden="true"
                                        />
                                        <span>Copy SEO MCP prompt</span>
                                        <Copy
                                            className="h-3 w-3 text-ink-muted"
                                            strokeWidth={1.75}
                                            aria-hidden="true"
                                        />
                                    </Button>
                                )}
                            </div>
                        ) : null
                    }
                />
            )}

            {/* Delete Entry Action (Edit Mode) */}
            {mode === 'edit' && deleteUrl && collection.permissions.canDelete && (
                <div className="border-t border-border pt-4">
                    <Button
                        type="button"
                        variant="ghost"
                        size="sm"
                        onClick={() => setDeleteDialogOpen(true)}
                        className="w-full justify-start gap-2 text-danger hover:bg-danger-soft hover:text-danger"
                    >
                        <Trash2 className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />
                        <span>Delete {collection.singularTitle.toLowerCase()}</span>
                    </Button>
                </div>
            )}
        </div>
    );

    // Search Result Preview card for the SEO section tab (`frame:f5i469orqq`).
    const renderSeoPreview = () => {
        const metaTitle =
            extractSeoString(
                watchedData,
                ['seo_meta_title', 'meta_title', 'seo_title'],
                ['seo_meta_title', 'meta_title', 'seo_title', 'title', 'name'],
                ['title', 'name'],
            ) ?? pageHeadingTitle;
        const metaDesc =
            extractSeoString(
                watchedData,
                ['seo_meta_description', 'meta_description', 'seo_description'],
                [
                    'seo_meta_description',
                    'meta_description',
                    'seo_description',
                    'description',
                    'excerpt',
                    'summary',
                ],
                ['excerpt', 'summary', 'description'],
            ) ?? 'Add a meta description to control how this entry appears in search results.';
        const canonical = extractSeoString(
            watchedData,
            ['canonical_url', 'seo_canonical', 'seo_canonical_url'],
            ['canonical_url', 'seo_canonical', 'seo_canonical_url', 'canonical'],
        );
        const domain = activeSite?.domain || 'example.com';
        const resolvedPath = entry.uri || `/${watchedSlug || 'entry-slug'}`;
        const previewUrl = canonical || `https://${domain}${resolvedPath}`;
        const datePrefix = formatPreviewDate(watchedPublishedAt);

        return (
            <div className="space-y-2 pt-2">
                <div className="flex items-baseline justify-between">
                    <span className="text-[13px] font-medium text-ink">
                        Search result preview
                    </span>
                    <span className="font-mono text-[11px] text-ink-muted">Desktop</span>
                </div>
                <div
                    data-testid="seo-search-preview"
                    className="rounded-md border border-border bg-surface p-4 shadow-sm"
                >
                    <div className="flex items-center gap-2.5">
                        <span
                            className="grid h-7 w-7 shrink-0 place-items-center rounded-full border border-border bg-subtle text-[10px] font-semibold text-ink-secondary"
                            aria-hidden="true"
                        >
                            {activeSite?.monogram ?? 'ST'}
                        </span>
                        <div className="min-w-0 leading-tight">
                            <div className="truncate text-[13px] font-medium text-ink">
                                {activeSite?.name ?? 'Stoke Site'}
                            </div>
                            <div className="truncate font-mono text-[11px] text-ink-muted">
                                {previewUrl}
                            </div>
                        </div>
                    </div>
                    <div className="mt-2.5 truncate text-[17px] font-medium leading-snug text-ink">
                        {metaTitle}
                    </div>
                    <p className="mt-1 line-clamp-2 text-[13px] leading-relaxed text-ink-secondary">
                        {datePrefix ? `${datePrefix} — ` : ''}
                        {metaDesc}
                    </p>
                </div>
            </div>
        );
    };

    const activeMainSection =
        mainSections.find((s) => s.key === activeTab) ?? mainSections[0] ?? null;
    const isWideBuilderCanvas = Boolean(
        activeMainSection?.fields.some((f) => f.type === 'replicator'),
    );

    const promotedTitleError = promotedTitleField
        ? getErrorMessageAtPath(form.formState.errors, `data.${promotedTitleField.handle}`)
        : undefined;

    const resolvedPreviewUri = livePreviewUri || entry.uri || `/${watchedSlug || 'preview'}`;

    const editorColumn = (
        <div
            onFocusCapture={handleEditorFocusCapture}
            onBlurCapture={handleEditorBlurCapture}
            className="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden bg-canvas"
        >
            {/* Sticky Horizontal Section Tabs + Locale Switcher */}
            {(mainSections.length > 1 || localeSwitcher) && (
                <BlueprintSectionTabs
                    sections={mainSections}
                    activeSectionKey={activeTab}
                    onSelectSection={setActiveTab}
                    flattenedErrors={flattenedErrors}
                    data={watchedData}
                    excludeHandles={excludeTitleSet}
                    extra={localeSwitcher}
                    className={cn(focusMode && 'justify-center')}
                />
            )}

            {/* Provisional Auto-Save Resume / Discard Banner (`T5.5`) */}
            {pendingAutosaveBanner && mode === 'edit' && (
                <div
                    role="status"
                    data-testid="entry-autosave-banner"
                    className="flex shrink-0 flex-wrap items-center justify-between gap-2 border-b border-border bg-subtle px-4 py-2 text-xs sm:px-6"
                >
                    <div className="flex min-w-0 items-center gap-2 text-ink-secondary">
                        <FileClock
                            className="h-3.5 w-3.5 shrink-0 text-ink-muted"
                            strokeWidth={1.5}
                            aria-hidden="true"
                        />
                        <span className="truncate">
                            Provisional draft auto-saved {pendingAutosaveBanner.updatedRelative}{' '}
                            (not yet published).
                        </span>
                    </div>
                    <div className="flex shrink-0 items-center gap-3">
                        <button
                            type="button"
                            onClick={() => handleResumeAutosave(pendingAutosaveBanner)}
                            className="font-medium text-ink underline decoration-signal-strong underline-offset-2 transition-colors hover:decoration-signal cursor-pointer"
                        >
                            Resume draft
                        </button>
                        <button
                            type="button"
                            disabled={discardingAutosave}
                            onClick={() => void handleDiscardAutosave()}
                            className="font-medium text-ink-secondary transition-colors hover:text-ink disabled:opacity-50 cursor-pointer"
                        >
                            {discardingAutosave ? 'Discarding…' : 'Discard auto-save'}
                        </button>
                    </div>
                </div>
            )}

            {/* Scrollable `68ch` Canvas */}
            <div
                ref={canvasRef}
                data-editor-canvas=""
                scroll-region=""
                className={cn(
                    'flex-1 overflow-y-auto pb-24 pt-6',
                    splitPreviewOpen
                        ? 'px-6 lg:px-8 lg:pt-8'
                        : 'px-4 sm:px-8 lg:px-12 lg:pt-10',
                )}
            >
                <form
                    onSubmit={(e) => {
                        e.preventDefault();
                        void submitEntry();
                    }}
                    noValidate
                    className={cn(
                        'mx-auto w-full space-y-6',
                        isWideBuilderCanvas
                            ? 'max-w-[880px]'
                            : 'max-w-[var(--editor-prose-max)]',
                    )}
                >
                    {/* Primary Section Eyebrow + Borderless Display Title (`frame:8b0s8m1xx1`, `dgj56fw6qs`, `x3jnuw562v`) */}
                    {promotedTitleField &&
                        (mainSections.length <= 1 || activeTab === mainSections[0]?.key) && (
                            <div
                                data-field-path={`data.${promotedTitleField.handle}`}
                                data-preview-linked={
                                    activeLinkedFieldPath === `data.${promotedTitleField.handle}`
                                        ? 'true'
                                        : undefined
                                }
                                className={cn(
                                    'space-y-2.5',
                                    activeLinkedFieldPath === `data.${promotedTitleField.handle}` &&
                                        'stoke-linked-title',
                                )}
                            >
                                {!splitPreviewOpen && (
                                    <div className="flex flex-wrap items-center justify-between gap-2">
                                        <div className="flex min-w-0 items-center gap-1.5 font-mono text-[11px] uppercase tracking-[0.6px] text-ink-muted">
                                            <FileText
                                                className="h-3.5 w-3.5 shrink-0"
                                                strokeWidth={1.75}
                                                aria-hidden="true"
                                            />
                                            <span className="font-semibold">{collection.title}</span>
                                            <span>·</span>
                                            <span className="truncate normal-case tracking-normal">
                                                {entry.sourcePath}
                                            </span>
                                        </div>
                                        {localizationFieldMeta?.isLocalized && (
                                            <FieldLocalizationBadges
                                                handle={promotedTitleField.handle}
                                                localization={localizationFieldMeta}
                                            />
                                        )}
                                    </div>
                                )}

                                <Controller
                                    control={form.control}
                                    name={`data.${promotedTitleField.handle}`}
                                    render={({ field: rhfField }) => (
                                        <textarea
                                            ref={(node) => {
                                                titleTextareaRef.current = node;
                                                rhfField.ref(node);
                                            }}
                                            id={`editor-${promotedTitleField.handle}`}
                                            rows={1}
                                            disabled={
                                                !canWrite ||
                                                saving ||
                                                Boolean(
                                                    localizationFieldMeta?.isLocalized &&
                                                        localizationFieldMeta.nonLocalizableHandles.has(
                                                            promotedTitleField.handle,
                                                        ),
                                                )
                                            }
                                            value={
                                                typeof rhfField.value === 'string'
                                                    ? rhfField.value
                                                    : ''
                                            }
                                            onChange={(e) => rhfField.onChange(e.target.value)}
                                            onBlur={rhfField.onBlur}
                                            onKeyDown={(e) => {
                                                if (e.key === 'Enter') {
                                                    e.preventDefault();
                                                    const container = canvasRef.current;
                                                    if (!container) return;
                                                    const candidates = Array.from(
                                                        container.querySelectorAll<HTMLElement>(
                                                            'textarea, input:not([type="hidden"]), [contenteditable="true"]',
                                                        ),
                                                    ).filter(
                                                        (el) =>
                                                            el !== titleTextareaRef.current &&
                                                            !el.hasAttribute('disabled'),
                                                    );
                                                    candidates[0]?.focus();
                                                }
                                            }}
                                            placeholder={`Untitled ${collection.singularTitle.toLowerCase()}…`}
                                            aria-label={promotedTitleField.display}
                                            aria-invalid={Boolean(promotedTitleError)}
                                            className="block w-full resize-none overflow-hidden border-0 bg-transparent p-0 text-[1.875rem] font-bold leading-[1.2] tracking-[-0.025em] text-ink placeholder:text-ink-disabled focus:outline-none disabled:opacity-60"
                                        />
                                    )}
                                />

                                {splitPreviewOpen && (
                                    <div className="inline-flex max-w-full items-center gap-1.5 rounded-sm border border-border bg-subtle px-2 py-0.5 font-mono text-xs text-ink-secondary">
                                        <Link2
                                            className="h-3 w-3 shrink-0 text-ink-muted"
                                            strokeWidth={1.5}
                                            aria-hidden="true"
                                        />
                                        <span className="truncate">{resolvedPreviewUri}</span>
                                    </div>
                                )}

                                {promotedTitleError && (
                                    <p role="alert" className="text-xs font-medium text-danger">
                                        {promotedTitleError}
                                    </p>
                                )}
                            </div>
                        )}

                    {/* Dynamic Blueprint Section Form */}
                    <BlueprintForm
                        blueprint={blueprint}
                        form={form}
                        context={fieldContext}
                        placement="main"
                        activeTab={activeTab}
                        onActiveTabChange={setActiveTab}
                        hideTabBar
                        excludeFieldHandles={excludeTitleHandles}
                        idPrefix="main"
                        disabled={!canWrite || saving}
                        renderSectionHeader={(section) =>
                            isSeoSection(section) ? (
                                <div className="flex flex-wrap items-start justify-between gap-3 pb-1">
                                    <div className="space-y-1">
                                        <h2 className="text-lg font-semibold tracking-[-0.01em] text-ink">
                                            Search &amp; sharing
                                        </h2>
                                        <p className="text-sm text-ink-muted">
                                            How this entry appears in search results and when
                                            it&apos;s shared.
                                        </p>
                                    </div>
                                    {mode === 'edit' &&
                                        entry.id &&
                                        canWrite &&
                                        (aiTextReady ? (
                                            <Button
                                                type="button"
                                                variant="outline"
                                                size="sm"
                                                disabled={fillingSeo || saving}
                                                data-testid="ai-fill-seo-btn"
                                                onClick={() => void handleFillSeoMetadata()}
                                                className="h-8 gap-1.5 text-[12.5px] font-medium"
                                            >
                                                {fillingSeo ? (
                                                    <Loader2
                                                        className="h-3.5 w-3.5 animate-spin text-ai"
                                                        aria-hidden="true"
                                                    />
                                                ) : (
                                                    <AiIcon
                                                        className="h-3.5 w-3.5 text-ai"
                                                        strokeWidth={1.75}
                                                        aria-hidden="true"
                                                    />
                                                )}
                                                <span>
                                                    {fillingSeo
                                                        ? 'Filling SEO…'
                                                        : 'Fill SEO metadata'}
                                                </span>
                                            </Button>
                                        ) : sectionHasSeoFields(section) ? (
                                            <Button
                                                type="button"
                                                variant="outline"
                                                size="sm"
                                                disabled={saving}
                                                data-testid="copy-mcp-seo-prompt-btn"
                                                onClick={() => void handleCopySeoMcpPrompt()}
                                                className="h-8 gap-1.5 text-[12.5px] font-medium"
                                            >
                                                <AiIcon
                                                    className="h-3.5 w-3.5 text-ai"
                                                    strokeWidth={1.75}
                                                    aria-hidden="true"
                                                />
                                                <span>Copy SEO MCP prompt</span>
                                                <Copy
                                                    className="h-3 w-3 text-ink-muted"
                                                    strokeWidth={1.75}
                                                    aria-hidden="true"
                                                />
                                            </Button>
                                        ) : null)}
                                </div>
                            ) : null
                        }
                        renderSectionFooter={(section) =>
                            isSeoSection(section) ? renderSeoPreview() : null
                        }
                    />

                    {/* Fallback Markdown Body Editor when Blueprint omits a body/content field OR entry carries flat-file bodyMarkdown below frontmatter */}
                    {(!hasBodyFieldInMain ||
                        entry.bodyMarkdown.trim().length > 0 ||
                        watchedBodyMarkdown.trim().length > 0) &&
                        (mainSections.length <= 1 || activeTab === mainSections[0]?.key) && (
                            <FieldLocalizationContext.Provider value={localizationFieldMeta}>
                                <Controller
                                    control={form.control}
                                    name="bodyMarkdown"
                                    render={({ field: rhfField }) => (
                                        <MarkdownField
                                            field={{
                                                handle: 'body_markdown',
                                                display: hasBodyFieldInMain
                                                    ? 'Document Body (Markdown)'
                                                    : 'Body',
                                                type: 'markdown',
                                                required: false,
                                            }}
                                            name="bodyMarkdown"
                                            id="entry-body-markdown"
                                            value={rhfField.value}
                                            onChange={(nextVal) => rhfField.onChange(nextVal ?? '')}
                                            onBlur={rhfField.onBlur}
                                            disabled={!canWrite || saving}
                                            context={fieldContext}
                                        />
                                    )}
                                />
                            </FieldLocalizationContext.Provider>
                        )}
                </form>
            </div>
        </div>
    );

    return (
        <StudioLayout
            activeSection="collections"
            activeCollectionHandle={collection.handle}
            focusMode={focusMode}
            collapseRail={splitPreviewOpen}
            noMainScroll
            activeSiteOverride={entrySiteObj}
            onSwitchSite={(site) =>
                handleSelectTopBarSite(
                    site,
                    locales.find((loc) => loc.site === site.handle),
                )
            }
            customTopBar={({ openCommandPalette, userMenu }) => (
                <>
                    {/* Mobile Top Bar (`frame:av7yt46j02`, <1024px) */}
                    <div className="flex w-full items-center gap-2 lg:hidden">
                        <Link
                            href={collection.indexUrl}
                            aria-label={`Back to ${collection.title}`}
                            className="inline-flex h-9 w-9 shrink-0 items-center justify-center rounded-md text-ink-secondary hover:bg-subtle hover:text-ink"
                        >
                            <ArrowLeft className="h-[18px] w-[18px]" strokeWidth={1.75} aria-hidden="true" />
                        </Link>
                        <div className="min-w-0 flex-1 leading-tight">
                            <div className="truncate text-xs text-ink-muted">
                                {collection.title}
                            </div>
                            <div className="mt-0.5 flex items-center gap-1.5 text-xs font-medium">
                                {isDirty ? (
                                    <>
                                        <span
                                            className="h-1.5 w-1.5 rounded-full bg-signal"
                                            aria-hidden="true"
                                        />
                                        <span className="text-ink-muted">Unsaved</span>
                                    </>
                                ) : (
                                    <>
                                        <CheckCircle2
                                            className="h-3 w-3 text-published"
                                            strokeWidth={2}
                                            aria-hidden="true"
                                        />
                                        <span className="text-ink-muted">Saved</span>
                                    </>
                                )}
                            </div>
                        </div>
                        {aiTextReady && (
                            <Button
                                type="button"
                                variant="outline"
                                size="sm"
                                aria-label="Open AI Studio"
                                aria-pressed={aiStudioOpen}
                                data-testid="entry-ai-studio-mobile-trigger"
                                onClick={toggleAiStudio}
                                className="h-8 w-8 px-0"
                            >
                                <AiIcon className="h-3.5 w-3.5 text-ai" strokeWidth={1.75} aria-hidden="true" />
                            </Button>
                        )}
                        <Button
                            type="button"
                            variant="secondary"
                            size="sm"
                            onClick={() => setMobileDetailsOpen(true)}
                            className="gap-1.5"
                        >
                            <SlidersHorizontal className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />
                            <span>Details</span>
                        </Button>
                        {canWrite && (
                            <Button
                                type="button"
                                size="sm"
                                disabled={saving}
                                onClick={() => void submitEntry(primaryTargetStatus)}
                            >
                                {saving ? 'Saving…' : primaryActionLabel}
                            </Button>
                        )}
                    </div>

                    {/* Desktop Top Bar (`frame:dgj56fw6qs`, `5gdd8s0umz`, `bplwonqujf`, `gsalcuvja8`, `1wo4w6opw7`, >=1024px) */}
                    <div className="hidden w-full items-center gap-2.5 lg:flex">
                        {showTopBarSiteSwitcher && activeSite && (
                            <SiteSwitcher
                                sites={allSites}
                                activeSite={activeSite}
                                cpPrefix={cpPrefix}
                                entryLocales={locales}
                                onSelectSite={handleSelectTopBarSite}
                            />
                        )}

                        <nav
                            aria-label="Breadcrumb"
                            className="flex min-w-0 items-center gap-1.5 text-[13px] text-ink-muted"
                        >
                            <Link
                                href={collection.indexUrl}
                                className="shrink-0 transition-colors hover:text-ink"
                            >
                                {collection.title}
                            </Link>
                            <ChevronRight className="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
                            <span className="max-w-[220px] truncate font-medium text-ink">
                                {pageHeadingTitle}
                            </span>
                            {splitPreviewOpen && isDirty && (
                                <span
                                    title="Unsaved changes"
                                    className="ml-1 h-1.5 w-1.5 shrink-0 rounded-full bg-signal"
                                    aria-label="Unsaved changes"
                                />
                            )}
                        </nav>

                        {(mode === 'edit' || splitPreviewOpen) && (
                            <StatusChip status={watchedStatus || 'draft'} variant="pill" size="sm" />
                        )}

                        {mode === 'edit' && coEditors.length > 0 && (
                            <PresenceAvatarStack members={coEditors} />
                        )}

                        {/* Focus Mode Saved Status */}
                        {focusMode && (
                            <div className="flex items-center gap-2 text-xs text-ink-muted">
                                {isDirty ? (
                                    <>
                                        <span
                                            className="h-1.5 w-1.5 rounded-full bg-signal"
                                            aria-hidden="true"
                                        />
                                        <span className="tabular-nums">
                                            {dirtyCount} unsaved {dirtyCount === 1 ? 'change' : 'changes'}
                                        </span>
                                    </>
                                ) : (
                                    <>
                                        <CheckCircle2
                                            className="h-3.5 w-3.5 text-published"
                                            strokeWidth={2}
                                            aria-hidden="true"
                                        />
                                        <span>
                                            {entry.updatedLabel
                                                ? entry.updatedLabel.startsWith('Saved')
                                                    ? entry.updatedLabel
                                                    : `Saved · ${entry.updatedLabel}`
                                                : 'Saved'}
                                        </span>
                                    </>
                                )}
                            </div>
                        )}

                        {!focusMode && !splitPreviewOpen && (
                            <div className="ml-auto flex items-center gap-2">
                                <button
                                    type="button"
                                    onClick={openCommandPalette}
                                    aria-label="Open command palette"
                                    className="inline-flex h-8 w-[210px] items-center gap-2 rounded-md border border-border bg-canvas pl-2.5 pr-1.5 text-[13px] text-ink-muted transition-colors hover:border-border-strong hover:text-ink-secondary cursor-pointer"
                                >
                                    <Search className="h-3.5 w-3.5 shrink-0" strokeWidth={1.75} aria-hidden="true" />
                                    <span className="flex-1 truncate text-left">
                                        Search or jump to…
                                    </span>
                                    <Kbd>⌘K</Kbd>
                                </button>

                                <Button
                                    type="button"
                                    variant="ghost"
                                    size="sm"
                                    aria-pressed={splitPreviewOpen}
                                    onClick={toggleSplitPreview}
                                    className="gap-1.5 text-ink-secondary"
                                >
                                    <Eye className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />
                                    <span>Preview</span>
                                    <Kbd>⌘⇧P</Kbd>
                                </Button>

                                {aiTextReady && (
                                    <Tooltip>
                                        <TooltipTrigger asChild>
                                            <button
                                                type="button"
                                                onClick={toggleAiStudio}
                                                aria-label="Open AI Studio"
                                                aria-pressed={aiStudioOpen}
                                                data-testid="entry-ai-studio-trigger"
                                                className={cn(
                                                    'inline-flex h-8 items-center gap-1.5 rounded-md border px-2 text-xs font-medium transition-colors cursor-pointer',
                                                    aiStudioOpen
                                                        ? 'border-ai-border bg-ai-soft text-ink'
                                                        : 'border-border bg-surface text-ink-secondary hover:border-border-strong hover:bg-subtle hover:text-ink',
                                                )}
                                            >
                                                <AiIcon
                                                    className="h-3.5 w-3.5 text-ai"
                                                    strokeWidth={1.75}
                                                    aria-hidden="true"
                                                />
                                                <Kbd>⌘J</Kbd>
                                            </button>
                                        </TooltipTrigger>
                                        <TooltipContent>AI Studio (⌘J)</TooltipContent>
                                    </Tooltip>
                                )}

                                <Tooltip>
                                    <TooltipTrigger asChild>
                                        <button
                                            type="button"
                                            onClick={toggleInspector}
                                            aria-label={
                                                inspectorOpen
                                                    ? 'Hide meta inspector'
                                                    : 'Show meta inspector'
                                            }
                                            aria-pressed={inspectorOpen}
                                            className={cn(
                                                'inline-flex h-8 w-8 items-center justify-center rounded-md border transition-colors cursor-pointer',
                                                inspectorOpen
                                                    ? 'border-border-strong bg-subtle text-ink'
                                                    : 'border-transparent text-ink-muted hover:bg-subtle hover:text-ink',
                                            )}
                                        >
                                            <PanelRight
                                                className="h-4 w-4"
                                                strokeWidth={1.75}
                                                aria-hidden="true"
                                            />
                                        </button>
                                    </TooltipTrigger>
                                    <TooltipContent>Toggle Inspector (⌘\)</TooltipContent>
                                </Tooltip>

                                <Tooltip>
                                    <TooltipTrigger asChild>
                                        <button
                                            type="button"
                                            onClick={toggleFocusMode}
                                            aria-label="Enter focus mode"
                                            aria-pressed={focusMode}
                                            className="inline-flex h-8 w-8 items-center justify-center rounded-md text-ink-muted transition-colors hover:bg-subtle hover:text-ink cursor-pointer"
                                        >
                                            <Maximize2
                                                className="h-3.5 w-3.5"
                                                strokeWidth={1.75}
                                                aria-hidden="true"
                                            />
                                        </button>
                                    </TooltipTrigger>
                                    <TooltipContent>Focus Mode (⌘.)</TooltipContent>
                                </Tooltip>
                            </div>
                        )}

                        <div
                            className={cn(
                                'flex items-center gap-2.5',
                                (focusMode || splitPreviewOpen) && 'ml-auto',
                            )}
                        >
                            {/* Split Preview Active Toggle + Secondary Save (`frame:x3jnuw562v`) */}
                            {splitPreviewOpen && (
                                <>
                                    <button
                                        type="button"
                                        aria-pressed={splitPreviewOpen}
                                        onClick={toggleSplitPreview}
                                        className="inline-flex h-8 items-center gap-1.5 rounded-md border border-border-accent-soft bg-accent-soft px-2.5 text-xs font-medium text-ink transition-colors hover:opacity-90 cursor-pointer"
                                    >
                                        <Columns2
                                            className="h-3.5 w-3.5 text-signal-strong"
                                            strokeWidth={1.5}
                                            aria-hidden="true"
                                        />
                                        <span>Split Preview</span>
                                        <Kbd className="border-border-accent-soft bg-surface/80 text-ink-secondary">
                                            ⌘⇧P
                                        </Kbd>
                                    </button>
                                    {canWrite && (
                                        <Button
                                            type="button"
                                            variant="secondary"
                                            size="sm"
                                            disabled={saving}
                                            onClick={() => void submitEntry(watchedStatus || 'draft')}
                                        >
                                            {saving ? 'Saving…' : 'Save'}
                                        </Button>
                                    )}
                                </>
                            )}

                            {focusMode && (
                                <Tooltip>
                                    <TooltipTrigger asChild>
                                        <button
                                            type="button"
                                            onClick={toggleFocusMode}
                                            aria-label="Exit focus mode"
                                            className="inline-flex h-8 w-8 items-center justify-center rounded-md text-ink-muted transition-colors hover:bg-subtle hover:text-ink cursor-pointer"
                                        >
                                            <Minimize2
                                                className="h-3.5 w-3.5"
                                                strokeWidth={1.75}
                                                aria-hidden="true"
                                            />
                                        </button>
                                    </TooltipTrigger>
                                    <TooltipContent>Exit Focus Mode (⌘.)</TooltipContent>
                                </Tooltip>
                            )}

                            {/* Unsaved changes quiet indicator + Discard (`frame:dgj56fw6qs` / `f5i469orqq`) */}
                            {!focusMode && !splitPreviewOpen && isDirty && (
                                <div className="flex items-center gap-2.5 text-xs">
                                    <span className="inline-flex items-center gap-1.5 text-ink-muted tabular-nums">
                                        <span
                                            className="h-1.5 w-1.5 rounded-full bg-signal"
                                            aria-hidden="true"
                                        />
                                        <span>
                                            {dirtyCount} unsaved{' '}
                                            {dirtyCount === 1 ? 'change' : 'changes'}
                                            {activeAutosave
                                                ? ` · Auto-saved ${activeAutosave.updatedRelative}`
                                                : ''}
                                        </span>
                                    </span>
                                    <button
                                        type="button"
                                        disabled={saving}
                                        onClick={handleDiscardChanges}
                                        className="font-medium text-ink-secondary transition-colors hover:text-ink cursor-pointer"
                                    >
                                        Discard
                                    </button>
                                </div>
                            )}

                            {/* Assigned Reviewer Action Bar (`frame:gsalcuvja8`) OR Ghost Publish Split Popover (`frame:bplwonqujf`, `qiawk7eah0`, `u23ae2d2bi`) */}
                            {showReviewerActionBar && activeReview ? (
                                <ReviewerActionBar
                                    review={activeReview}
                                    busy={workflowBusy || saving}
                                    onApproveAndPublish={() => handleReviewDecision('approve')}
                                    onRequestChanges={(feedback) =>
                                        handleReviewDecision('request_changes', feedback)
                                    }
                                />
                            ) : canWrite ? (
                                <PublishPopover
                                    status={watchedStatus || 'draft'}
                                    siteDomain={activeSite?.domain || 'example.com'}
                                    canPublish={canPublish}
                                    canEdit={canWrite}
                                    busy={workflowBusy || saving}
                                    disabled={saving || workflowBusy}
                                    activeSchedule={activeSchedule}
                                    reviewers={reviewers}
                                    open={publishPopoverOpen}
                                    onOpenChange={setPublishPopoverOpen}
                                    onPublishNow={() => {
                                        void executeWorkflowTransition('publish', {}, 'published');
                                    }}
                                    onSchedule={(publishAtIso) => {
                                        void executeWorkflowTransition(
                                            'schedule',
                                            { publishAt: publishAtIso },
                                            'scheduled',
                                        );
                                    }}
                                    onSubmitForReview={({ reviewerId, note }) => {
                                        void executeWorkflowTransition(
                                            'submit-review',
                                            {
                                                reviewerId,
                                                note: note.trim() || undefined,
                                            },
                                            'in_review',
                                        );
                                    }}
                                    onRevertToDraft={() => {
                                        void executeWorkflowTransition('draft', {}, 'draft');
                                    }}
                                />
                            ) : null}

                            {!focusMode && !splitPreviewOpen && userMenu}
                        </div>
                    </div>
                </>
            )}
        >
            <Head title={`${pageHeadingTitle} · ${collection.title}`} />

            {/* Multi-User Live Presence Banner (`T5.3`, `frame:5gdd8s0umz`) */}
            {mode === 'edit' && (
                <PresenceBanner coEditors={coEditors} isConnected={presenceConnected} />
            )}

            {/* Non-destructive notice when AI Studio writes to disk while local form has unsaved edits */}
            {externalAiUpdateBanner && (
                <div
                    role="status"
                    data-testid="ai-external-update-banner"
                    className="flex flex-wrap items-center justify-between gap-2 border-b border-ai-border bg-ai-soft/60 px-4 py-2 text-xs text-ink"
                >
                    <div className="flex items-center gap-2">
                        <AiIcon className="h-3.5 w-3.5 shrink-0 text-ai" aria-hidden="true" />
                        <span>
                            AI Studio updated this entry on disk while you have unsaved edits.
                        </span>
                    </div>
                    <div className="flex items-center gap-2">
                        <Button
                            type="button"
                            size="sm"
                            variant="outline"
                            onClick={() => {
                                dismissExternalAiUpdateBanner();
                                reloadEntryWorkflowProps();
                            }}
                            className="h-7 px-2.5 text-xs"
                        >
                            Reload from disk
                        </Button>
                        <Button
                            type="button"
                            size="sm"
                            variant="ghost"
                            onClick={dismissExternalAiUpdateBanner}
                            className="h-7 px-2 text-xs text-ink-secondary"
                        >
                            Keep my edits
                        </Button>
                    </div>
                </div>
            )}

            <PreviewLinkProvider value={previewLinkContextValue}>
            {splitPreviewOpen ? (
                <div className="relative flex min-h-0 flex-1 overflow-hidden">
                    <SplitPreviewLayout
                        editorPane={editorColumn}
                        previewPane={
                            <LivePreviewPane
                                collection={collection.handle}
                                entryId={entry.id ?? null}
                                site={entry.site}
                                blueprint={watchedBlueprint}
                                blueprintDef={blueprint}
                                slug={watchedSlug}
                                status={watchedStatus}
                                publishedAt={watchedPublishedAt ?? null}
                                originId={watchedOriginId}
                                data={watchedData}
                                bodyMarkdown={watchedBodyMarkdown}
                                isDirty={isDirty}
                                fallbackUri={entry.uri ?? null}
                                cpPrefix={cpPrefix}
                                clickToEditEnabled={clickToEditEnabled}
                                onClickToEditChange={(next) => {
                                    setClickToEditEnabled(next);
                                    if (!next) {
                                        setSelectedPreviewTarget(null);
                                        setPreviewSelectionOrigin(null);
                                    }
                                }}
                                selectedTarget={
                                    clickToEditOverlaysActive ? selectedPreviewTarget : null
                                }
                                selectionOrigin={previewSelectionOrigin}
                                onSelectTarget={handleSelectPreviewTarget}
                                onSelectEntry={handleOpenPreviewReferencedEntry}
                                onBlockAction={handlePreviewBlockAction}
                                onMarkersAvailableChange={handleMarkersAvailableChange}
                                onRequestCloseOverlayUi={() => setSplitDetailsOpen(false)}
                                refreshTrigger={previewRefreshTick}
                                readOnly={!canWrite || saving}
                                onUriChange={setLivePreviewUri}
                            />
                        }
                    />

                    {/* Floating Right-Edge `Details` Sheet for Inspector Field Jumps (`frame:2w7gt43uej`, 336px, no dimming, no blur) */}
                    {splitDetailsOpen && (
                        <aside
                            ref={splitDetailsSheetRef}
                            role="dialog"
                            aria-modal="false"
                            aria-label="Details"
                            data-testid="split-preview-details-sheet"
                            onFocusCapture={handleEditorFocusCapture}
                            className="absolute inset-y-0 right-0 z-30 flex w-[var(--inspector-width)] max-w-[calc(100vw-3.5rem)] flex-col border-l border-border bg-surface shadow-slideout"
                        >
                            <div className="flex h-10 shrink-0 items-center gap-1.5 border-b border-border pl-5 pr-1.5">
                                <h2 className="mr-auto text-sm font-semibold leading-5 text-ink">
                                    Details
                                </h2>
                                <Kbd>Esc</Kbd>
                                <button
                                    type="button"
                                    title="Close"
                                    aria-label="Close details"
                                    onClick={() => setSplitDetailsOpen(false)}
                                    className="inline-flex h-7 w-7 items-center justify-center rounded-sm text-ink-secondary transition-colors hover:bg-subtle hover:text-ink cursor-pointer"
                                >
                                    <X className="h-4 w-4" strokeWidth={1.5} aria-hidden="true" />
                                </button>
                            </div>
                            <div
                                ref={splitDetailsScrollRef}
                                scroll-region=""
                                className="min-h-0 flex-1 overflow-y-auto"
                            >
                                {renderInspectorBody(false)}
                            </div>
                        </aside>
                    )}
                </div>
            ) : (
                <div className="flex min-h-0 flex-1 overflow-hidden">
                    {editorColumn}

                    {/* Collapsible 336px Desktop Right Meta Inspector (`>=1024px`) */}
                    {!focusMode && inspectorOpen && (
                        <aside
                            ref={inspectorRef}
                            aria-label="Entry details inspector"
                            data-testid="entry-meta-inspector"
                            scroll-region=""
                            className="hidden w-[var(--inspector-width)] shrink-0 flex-col overflow-y-auto border-l border-border bg-surface lg:flex"
                        >
                            {renderInspectorBody(false)}
                        </aside>
                    )}
                </div>
            )}
            </PreviewLinkProvider>

            {/* Mobile Bottom "Details" Sheet (`<1024px`, matching `frame:av7yt46j02`) */}
            <Sheet open={mobileDetailsOpen} onOpenChange={setMobileDetailsOpen}>
                <SheetContent side="bottom" hideCloseButton className="max-h-[85vh] p-0 lg:hidden">
                    <SheetTitle className="sr-only">Entry details</SheetTitle>
                    <SheetDescription className="sr-only">
                        Edit entry slug, publication status, publish date, relations, and locales.
                    </SheetDescription>
                    <div className="flex justify-center pt-2.5">
                        <span
                            className="h-1 w-9 rounded-full bg-border-strong"
                            aria-hidden="true"
                        />
                    </div>
                    <div className="flex items-center justify-between border-b border-border px-4 py-3">
                        <span className="text-[15px] font-semibold text-ink">Details</span>
                        <div className="flex items-center gap-3">
                            {mode === 'edit' && entry.id && (
                                <button
                                    type="button"
                                    onClick={() => {
                                        setMobileDetailsOpen(false);
                                        setRevisionsOpen(true);
                                    }}
                                    className="inline-flex items-center gap-1 text-xs font-medium text-ink-secondary hover:text-ink cursor-pointer"
                                >
                                    <History className="h-3.5 w-3.5" strokeWidth={1.5} aria-hidden="true" />
                                    <span>History</span>
                                </button>
                            )}
                            <button
                                type="button"
                                onClick={() => setMobileDetailsOpen(false)}
                                className="text-sm font-medium text-ink underline decoration-signal-strong underline-offset-2 transition-colors hover:decoration-signal cursor-pointer"
                            >
                                Done
                            </button>
                        </div>
                    </div>
                    <div className="overflow-y-auto">{renderInspectorBody(true)}</div>
                </SheetContent>
            </Sheet>

            {/* Revisions & Provisional Auto-Save Drawer (`T5.5`, `frame:gf41rk97bi`, `frame:2pbre0d4qv`) */}
            {mode === 'edit' && entry.id && (
                <RevisionsDrawer
                    open={revisionsOpen}
                    onOpenChange={setRevisionsOpen}
                    entryId={entry.id}
                    blueprintFields={allFields}
                    cpPrefix={cpPrefix}
                    onRestored={handleRevisionRestored}
                    onAutosaveDiscarded={() => {
                        setActiveAutosave(null);
                        setPendingAutosaveBanner(null);
                    }}
                    onResumeAutosave={handleResumeAutosave}
                />
            )}

            {/* Optimistic Concurrency 409 Conflict Modal & Field Review Drawer (`T5.3`, `frame:5gdd8s0umz`, `frame:o2iajxn4qe`) */}
            <ConflictResolutionModal
                open={conflictModalOpen}
                conflict={conflictState}
                blueprintFields={allFields}
                saving={saving}
                onOpenChange={setConflictModalOpen}
                onReloadAndReview={handleConflictReloadAndReview}
                onReloadLatest={handleConflictReloadLatest}
                onViewFieldDiff={handleConflictViewDiff}
                onOverwriteWithMine={handleConflictOverwrite}
            />
            <ConflictFieldReviewDrawer
                open={conflictDrawerOpen}
                readOnly={conflictDrawerReadOnly}
                conflict={conflictState}
                blueprintFields={allFields}
                saving={saving}
                onOpenChange={setConflictDrawerOpen}
                onSwitchToResolve={() => setConflictDrawerReadOnly(false)}
                onSaveMerged={handleConflictSaveMerged}
            />

            {/* Multi-Site Translation Changes Review Drawer (`T5.8`, `frame:026ak1gury`) */}
            {mode === 'edit' && entry.id && isLocalizedEntry && (
                <TranslationChangesDrawer
                    open={translationDrawerOpen}
                    onOpenChange={setTranslationDrawerOpen}
                    localization={props.localization}
                    currentSiteCode={currentLocale?.code ?? entry.site.toUpperCase()}
                    currentData={watchedData}
                    currentBodyMarkdown={watchedBodyMarkdown}
                    saving={savingTranslation}
                    onSaveTranslation={handleSaveTranslationChanges}
                />
            )}

            {/* Unsaved-Changes Leave Confirm Dialog (`frame:mi2f83c8z3`, 480px, no blur) */}
            <AlertDialog
                open={Boolean(pendingNavigationVisit)}
                onOpenChange={(open) => {
                    if (!open && !savingAndLeaving) {
                        setPendingNavigationVisit(null);
                        clearEntryViewportSnapshot();
                    }
                }}
            >
                <AlertDialogContent>
                    <AlertDialogHeader>
                        <div className="flex items-start gap-3.5">
                            <span
                                className="grid h-9 w-9 shrink-0 place-items-center rounded-md border border-warning-border bg-warning-soft text-draft"
                                aria-hidden="true"
                            >
                                <AlertTriangle className="h-4 w-4" strokeWidth={1.75} />
                            </span>
                            <div className="space-y-1.5">
                                <AlertDialogTitle>Leave without saving?</AlertDialogTitle>
                                <AlertDialogDescription>
                                    You changed {dirtyCount}{' '}
                                    {dirtyCount === 1 ? 'field' : 'fields'} in this entry. They
                                    aren&apos;t saved to{' '}
                                    <code className="rounded-sm bg-subtle px-1 py-0.5 font-mono text-xs text-ink">
                                        {entry.sourcePath}
                                    </code>{' '}
                                    yet.
                                </AlertDialogDescription>
                            </div>
                        </div>
                    </AlertDialogHeader>
                    <AlertDialogFooter className="sm:justify-between">
                        <button
                            type="button"
                            disabled={savingAndLeaving}
                            onClick={handleDiscardAndLeave}
                            className="inline-flex h-[var(--input-height)] items-center justify-center rounded-md px-3 text-sm font-medium text-danger transition-colors hover:bg-danger-soft cursor-pointer"
                        >
                            Discard changes
                        </button>
                        <div className="flex flex-col-reverse gap-2 sm:flex-row">
                            <AlertDialogCancel disabled={savingAndLeaving}>Stay</AlertDialogCancel>
                            <AlertDialogAction
                                disabled={savingAndLeaving}
                                onClick={(e) => {
                                    e.preventDefault();
                                    void handleSaveAndLeave();
                                }}
                                className="gap-2"
                            >
                                <span>{savingAndLeaving ? 'Saving…' : 'Save and leave'}</span>
                                <Kbd className="border-on-accent/25 bg-on-accent/15 text-on-accent">
                                    ⌘S
                                </Kbd>
                            </AlertDialogAction>
                        </div>
                    </AlertDialogFooter>
                </AlertDialogContent>
            </AlertDialog>

            {/* Single-Entry Delete Confirm Dialog (480px, no blur) */}
            <AlertDialog open={deleteDialogOpen} onOpenChange={setDeleteDialogOpen}>
                <AlertDialogContent>
                    <AlertDialogHeader>
                        <div className="flex items-start gap-3.5">
                            <span
                                className="grid h-9 w-9 shrink-0 place-items-center rounded-md border border-danger-border bg-danger-soft text-danger"
                                aria-hidden="true"
                            >
                                <Trash2 className="h-4 w-4" strokeWidth={1.75} />
                            </span>
                            <div className="space-y-1.5">
                                <AlertDialogTitle>
                                    Delete &ldquo;{pageHeadingTitle}&rdquo;?
                                </AlertDialogTitle>
                                <AlertDialogDescription>
                                    This removes{' '}
                                    <code className="rounded-sm bg-subtle px-1 py-0.5 font-mono text-xs text-ink">
                                        {entry.sourcePath}
                                    </code>{' '}
                                    from disk.
                                    {entry.backlinks.length > 0 && (
                                        <>
                                            {' '}
                                            Warning: {entry.backlinks.length} other{' '}
                                            {entry.backlinks.length === 1 ? 'entry links' : 'entries link'}{' '}
                                            to this entry.
                                        </>
                                    )}
                                </AlertDialogDescription>
                            </div>
                        </div>
                    </AlertDialogHeader>
                    <AlertDialogFooter>
                        <AlertDialogCancel disabled={deleting}>Cancel</AlertDialogCancel>
                        <AlertDialogAction
                            variant="destructive"
                            disabled={deleting}
                            onClick={(e) => {
                                e.preventDefault();
                                handleDeleteEntry();
                            }}
                        >
                            {deleting ? 'Deleting…' : 'Delete entry'}
                        </AlertDialogAction>
                    </AlertDialogFooter>
                </AlertDialogContent>
            </AlertDialog>
        </StudioLayout>
    );
}

/**
 * Dynamic Entry Editor (`T4.6` & `T4.7`) wrapped in Craft 5 `SlideoutStackProvider` + `SlideoutStackHost`.
 */
export default function EntriesEdit(props: EntryEditorPayload) {
    return (
        <SlideoutStackProvider
            key={`${props.collection.handle}:${props.blueprint.key}:${props.entry.id ?? 'new'}:${props.entry.site}`}
        >
            <EntryEditorWorkspace {...props} />
            <SlideoutStackHost rootLabel={props.collection.title} />
        </SlideoutStackProvider>
    );
}
