import * as React from 'react';
import {
    closestCenter,
    DndContext,
    KeyboardSensor,
    PointerSensor,
    useSensor,
    useSensors,
    type DragEndEvent,
} from '@dnd-kit/core';
import {
    arrayMove,
    SortableContext,
    sortableKeyboardCoordinates,
    useSortable,
    verticalListSortingStrategy,
} from '@dnd-kit/sortable';
import { CSS } from '@dnd-kit/utilities';
import { Head, Link, router, usePage } from '@inertiajs/react';
import {
    AlertCircle,
    ArrowDown,
    ArrowLeft,
    ArrowUp,
    Check,
    CheckCircle2,
    Code2,
    Copy,
    Eye,
    FileCode2,
    Globe2,
    GripVertical,
    Layers,
    Loader2,
    Plus,
    Puzzle,
    Search,
    Trash2,
} from 'lucide-react';
import { toast } from 'sonner';
import { gridSpanClassForWidth } from '@/components/fields/FieldRenderer';
import { FieldsetIcon, FieldTypeIcon } from '@/components/fields/FieldTypeIcon';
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
import { Switch } from '@/components/ui/switch';
import { Textarea } from '@/components/ui/textarea';
import { useSaveScope } from '@/hooks/useHotkeys';
import { StudioLayout } from '@/layouts/StudioLayout';
import { buildJsonHeaders, cpFetch } from '@/lib/csrf';
import { normalizeValidationErrors } from '@/lib/precognition';
import { cn } from '@/lib/utils';
import type { FieldType } from '@/types/blueprint';
import type { SharedPageProps } from '@/types/inertia';
import {
    isImportFieldEntry,
    isSchemaPresentationEntry,
    type BlueprintEditPayload,
    type EditableBlueprintFieldEntry,
    type EditableInlineFieldEntry,
    type EditableSchemaDocDto,
    type EditableSectionDto,
    type SchemaCatalogOptionDto,
} from '@/types/schemaBuilder';

type BlueprintEditPageProps = SharedPageProps & BlueprintEditPayload;

const WIDTH_OPTIONS = [25, 33, 50, 66, 75, 100] as const;
const RESERVED_BLOCK_HANDLES = new Set(['id', 'type', 'enabled']);

/**
 * Per-fieldtype allowlist of supported `config:` keys so switching a field's type in the visual
 * builder drops incompatible settings from the previous type while preserving shared ones
 * (e.g. `options` between `select` and `checkboxes`, or `collections` between `entries` and `link`).
 */
const ALLOWED_CONFIG_KEYS_BY_TYPE: Record<FieldType, ReadonlySet<string>> = {
    text: new Set(['placeholder', 'prepend', 'append', 'monospace', 'max_length', 'show_optional']),
    textarea: new Set(['placeholder', 'rows', 'max_length']),
    markdown: new Set(['placeholder']),
    aesop: new Set(['sets', 'allow_markdown_input', 'placeholder']),
    replicator: new Set(['blocks', 'min_items', 'max_items']),
    slug: new Set(['from', 'route']),
    number: new Set(['integer', 'step', 'min', 'max', 'prefix', 'suffix', 'placeholder']),
    toggle: new Set([]),
    select: new Set(['options', 'multiple', 'placeholder']),
    checkboxes: new Set(['options', 'inline']),
    date: new Set(['time_enabled', 'mode', 'min_date', 'max_date']),
    time: new Set(['format', 'min_time', 'max_time', 'step_minutes']),
    file: new Set([
        'multiple',
        'max_files',
        'max_size_mb',
        'allowed_extensions',
        'allowed_mimes',
        'storage_mode',
    ]),
    asset: new Set([
        'disk',
        'folder',
        'max_files',
        'multiple',
        'min_items',
        'max_items',
        'dimensions',
        'accept',
    ]),
    entries: new Set(['collections', 'multiple', 'min_items', 'max_items', 'display']),
    terms: new Set(['taxonomies', 'taxonomy', 'multiple', 'min_items', 'max_items', 'allow_create']),
    link: new Set(['collections']),
    code: new Set(['language']),
    color: new Set(['presets']),
    group: new Set(['fields']),
};

function sanitizeConfigForFieldType(
    config: Record<string, unknown>,
    nextType: FieldType,
): Record<string, unknown> {
    const allowed = ALLOWED_CONFIG_KEYS_BY_TYPE[nextType];
    const next: Record<string, unknown> = {};
    for (const [key, val] of Object.entries(config)) {
        if (allowed.has(key)) {
            next[key] = val;
        }
    }
    return next;
}

interface SelectionRef {
    sectionIndex: number;
    fieldIndex: number;
}

interface PreviewState {
    valid: boolean;
    yaml: string;
    jsonSchema: Record<string, unknown>;
    errors: Array<{ path: string; message: string }>;
    loading: boolean;
}

function slugifySnake(input: string): string {
    return input
        .toLowerCase()
        .trim()
        .replace(/[^a-z0-9]+/g, '_')
        .replace(/^_+|_+$/g, '')
        .slice(0, 64);
}

function uniqueHandle(base: string, existingHandles: Set<string>): string {
    const clean = slugifySnake(base) || 'field';
    if (!existingHandles.has(clean)) return clean;
    let i = 2;
    while (existingHandles.has(`${clean}_${i}`)) {
        i += 1;
    }
    return `${clean}_${i}`;
}

function collectAllHandles(sections: EditableSectionDto[]): Set<string> {
    const out = new Set<string>();
    for (const sec of sections) {
        for (const entry of sec.fields) {
            if (!isImportFieldEntry(entry) && !isSchemaPresentationEntry(entry)) {
                out.add(entry.handle);
            }
        }
    }
    return out;
}

function defaultFieldForType(type: FieldType, existingHandles: Set<string>): EditableInlineFieldEntry {
    const labelMap: Record<FieldType, string> = {
        text: 'Text',
        textarea: 'Textarea',
        slug: 'Slug',
        aesop: 'Rich Content',
        markdown: 'Markdown',
        code: 'Code Snippet',
        replicator: 'Blocks',
        group: 'Group',
        asset: 'Image',
        entries: 'Related Entries',
        terms: 'Categories',
        link: 'Link',
        select: 'Select',
        checkboxes: 'Options',
        toggle: 'Enabled',
        number: 'Number',
        date: 'Date',
        time: 'Time',
        file: 'File Upload',
        color: 'Color',
    };
    const baseLabel = labelMap[type] ?? 'Field';
    const handle = uniqueHandle(type === 'aesop' ? 'body' : baseLabel, existingHandles);
    const config: Record<string, unknown> = {};
    if (type === 'select' || type === 'checkboxes') {
        config.options = { option_a: 'Option A', option_b: 'Option B' };
    } else if (type === 'slug') {
        config.from = 'title';
    } else if (type === 'code') {
        config.language = 'rust';
    } else if (type === 'replicator') {
        config.blocks = [];
    } else if (type === 'aesop') {
        config.sets = [];
    } else if (type === 'group') {
        config.fields = [];
    }

    return {
        handle,
        display: baseLabel,
        type,
        instructions: null,
        required: false,
        localizable: type === 'text' || type === 'textarea' || type === 'aesop' || type === 'markdown',
        width: 100,
        validate: [],
        show_when: null,
        hide_when: null,
        config,
    };
}

function SortableFieldTile({
    id,
    entry,
    selected,
    isBlock,
    fieldset,
    onSelect,
    onRemove,
}: {
    id: string;
    entry: EditableBlueprintFieldEntry;
    selected: boolean;
    isBlock: boolean;
    /** Catalog row of the imported fieldset, when it exists. */
    fieldset?: SchemaCatalogOptionDto;
    onSelect: () => void;
    onRemove: () => void;
}) {
    const { attributes, listeners, setNodeRef, transform, transition, isDragging } = useSortable({
        id,
    });
    const style: React.CSSProperties = {
        transform: CSS.Transform.toString(transform),
        transition,
    };

    if (isSchemaPresentationEntry(entry)) {
        return (
            <div ref={setNodeRef} style={style} className="col-span-12">
                <div
                    role="button"
                    tabIndex={0}
                    data-builder-tile={`presentation:${entry.presentation}`}
                    onClick={onSelect}
                    onKeyDown={(e) => {
                        if (e.key === 'Enter' || e.key === ' ') {
                            e.preventDefault();
                            onSelect();
                        }
                    }}
                    className={cn(
                        'flex items-center gap-2.5 rounded-md border border-dashed px-3 py-2.5 transition-all cursor-pointer',
                        selected
                            ? 'border-signal-strong bg-row-selected ring-2 ring-signal/20'
                            : 'border-border-strong bg-subtle/40 hover:border-border-focus',
                        isDragging && 'opacity-70 shadow-md',
                    )}
                >
                    <button
                        type="button"
                        aria-label={`Reorder ${entry.presentation}`}
                        onClick={(e) => e.stopPropagation()}
                        className="inline-flex h-6 w-5 shrink-0 cursor-grab items-center justify-center rounded-xs text-ink-muted hover:text-ink"
                        {...attributes}
                        {...listeners}
                    >
                        <GripVertical className="h-3.5 w-3.5" />
                    </button>
                    <div className="min-w-0 flex-1">
                        <div className="flex items-center gap-2">
                            <span className="text-[12.5px] font-semibold capitalize text-ink">
                                {entry.presentation}
                            </span>
                            {entry.text && (
                                <span className="truncate text-xs text-ink-muted">{entry.text}</span>
                            )}
                        </div>
                    </div>
                    <button
                        type="button"
                        aria-label={`Remove ${entry.presentation}`}
                        onClick={(e) => {
                            e.stopPropagation();
                            onRemove();
                        }}
                        className="inline-flex h-6 w-6 items-center justify-center rounded-xs text-ink-muted hover:bg-danger-soft hover:text-danger cursor-pointer"
                    >
                        <Trash2 className="h-3.5 w-3.5" />
                    </button>
                </div>
            </div>
        );
    }

    if (isImportFieldEntry(entry)) {
        return (
            <div ref={setNodeRef} style={style} className="col-span-12">
                <div
                    role="button"
                    tabIndex={0}
                    data-builder-tile={`import:${entry.import}`}
                    onClick={onSelect}
                    onKeyDown={(e) => {
                        if (e.key === 'Enter' || e.key === ' ') {
                            e.preventDefault();
                            onSelect();
                        }
                    }}
                    className={cn(
                        'flex items-center gap-2.5 rounded-md border border-dashed px-3 py-2.5 transition-all cursor-pointer',
                        selected
                            ? 'border-signal-strong bg-row-selected ring-2 ring-signal/20'
                            : 'border-border-strong bg-subtle/50 hover:border-border-focus',
                        isDragging && 'opacity-70 shadow-md',
                    )}
                >
                    <button
                        type="button"
                        aria-label={`Reorder import ${entry.import}`}
                        onClick={(e) => e.stopPropagation()}
                        className="inline-flex h-6 w-5 shrink-0 cursor-grab items-center justify-center rounded-xs text-ink-muted hover:text-ink"
                        {...attributes}
                        {...listeners}
                    >
                        <GripVertical className="h-3.5 w-3.5" />
                    </button>
                    <span
                        className={cn(
                            'grid h-[26px] w-[26px] shrink-0 place-items-center rounded-md border border-dashed bg-surface',
                            selected ? 'border-signal-strong/40' : 'border-border-strong',
                        )}
                    >
                        <FieldsetIcon
                            handle={entry.import}
                            icon={fieldset?.icon}
                            className={selected ? 'text-signal-strong' : 'text-ink-secondary'}
                        />
                    </span>
                    <div className="min-w-0 flex-1">
                        <div className="flex flex-wrap items-center gap-2">
                            <span className="font-mono text-[12.5px] font-semibold text-ink">
                                import: {entry.import}
                            </span>
                            {entry.prefix && (
                                <span className="rounded-xs bg-surface px-1.5 py-0.5 font-mono text-[10.5px] text-ink-secondary border border-border">
                                    prefix: {entry.prefix}
                                </span>
                            )}
                            {fieldset && (
                                <span className="text-[11px] text-ink-muted tabular-nums">
                                    {fieldset.fieldCount}{' '}
                                    {fieldset.fieldCount === 1 ? 'field' : 'fields'}
                                </span>
                            )}
                        </div>
                    </div>
                    <button
                        type="button"
                        aria-label={`Remove import ${entry.import}`}
                        onClick={(e) => {
                            e.stopPropagation();
                            onRemove();
                        }}
                        className="inline-flex h-6 w-6 items-center justify-center rounded-xs text-ink-muted hover:bg-danger-soft hover:text-danger cursor-pointer"
                    >
                        <Trash2 className="h-3.5 w-3.5" />
                    </button>
                </div>
            </div>
        );
    }

    const spanClass = gridSpanClassForWidth(entry.width ?? 100);
    const isReserved = isBlock && RESERVED_BLOCK_HANDLES.has(entry.handle);

    return (
        <div ref={setNodeRef} style={style} className={spanClass}>
            <div
                role="button"
                tabIndex={0}
                data-builder-tile={entry.handle}
                onClick={onSelect}
                onKeyDown={(e) => {
                    if (e.key === 'Enter' || e.key === ' ') {
                        e.preventDefault();
                        onSelect();
                    }
                }}
                className={cn(
                    'group flex h-full flex-col justify-between gap-2 rounded-md border bg-surface p-3 transition-all cursor-pointer',
                    selected
                        ? 'border-signal-strong ring-2 ring-signal/20 bg-row-selected'
                        : isReserved
                          ? 'border-danger bg-danger-soft/30'
                          : 'border-border hover:border-border-strong',
                    isDragging && 'opacity-70 shadow-md',
                )}
            >
                <div className="flex items-start gap-2">
                    <button
                        type="button"
                        aria-label={`Reorder field ${entry.display}`}
                        onClick={(e) => e.stopPropagation()}
                        className="mt-0.5 inline-flex h-5 w-4 shrink-0 cursor-grab items-center justify-center rounded-xs text-ink-muted hover:text-ink"
                        {...attributes}
                        {...listeners}
                    >
                        <GripVertical className="h-3.5 w-3.5" />
                    </button>

                    <span
                        className={cn(
                            'grid h-[26px] w-[26px] shrink-0 place-items-center rounded-md border bg-surface',
                            selected ? 'border-signal-strong/40' : 'border-border',
                        )}
                    >
                        <FieldTypeIcon
                            type={entry.type}
                            className={selected ? 'text-signal-strong' : 'text-ink-secondary'}
                        />
                    </span>

                    <div className="min-w-0 flex-1">
                        <div className="flex items-center gap-1.5">
                            <span className="truncate text-[13px] font-semibold text-ink">
                                {entry.display || entry.handle}
                            </span>
                            {entry.required && (
                                <span
                                    title="Required"
                                    className="text-[12px] font-bold text-ink leading-none"
                                >
                                    *
                                </span>
                            )}
                        </div>
                        <div className="mt-0.5 flex flex-wrap items-center gap-1.5">
                            <code className="truncate font-mono text-[11px] text-ink-muted">
                                {entry.handle}
                            </code>
                            <span className="rounded-xs border border-border bg-subtle px-1.5 py-0.5 font-mono text-[10px] font-medium text-ink-secondary">
                                {entry.type}
                            </span>
                        </div>
                    </div>

                    <button
                        type="button"
                        aria-label={`Remove field ${entry.display}`}
                        onClick={(e) => {
                            e.stopPropagation();
                            onRemove();
                        }}
                        className="inline-flex h-6 w-6 shrink-0 items-center justify-center rounded-xs text-ink-muted opacity-0 transition-opacity group-hover:opacity-100 hover:bg-danger-soft hover:text-danger cursor-pointer"
                    >
                        <Trash2 className="h-3 w-3" />
                    </button>
                </div>

                <div className="flex items-center justify-between gap-2 border-t border-border/60 pt-1.5 text-[10.5px] text-ink-muted">
                    <div className="flex items-center gap-2">
                        {entry.localizable && (
                            <span className="inline-flex items-center gap-0.5" title="Localizable">
                                <Globe2 className="h-3 w-3" />
                                <span>Localizable</span>
                            </span>
                        )}
                        {entry.show_when && (
                            <span className="inline-flex items-center gap-0.5 text-ink-secondary">
                                <Eye className="h-3 w-3" />
                                <span>Conditional</span>
                            </span>
                        )}
                        {isReserved && (
                            <span className="font-medium text-danger">Reserved handle</span>
                        )}
                    </div>
                    <span className="font-mono tabular-nums">{entry.width ?? 100}%</span>
                </div>
            </div>
        </div>
    );
}

function LineNumberedCode({ code, testId }: { code: string; testId: string }) {
    const lines = React.useMemo(() => code.replace(/\n$/, '').split('\n'), [code]);
    return (
        <div
            data-testid={testId}
            className="overflow-x-auto rounded-lg border border-border bg-surface font-mono text-[12.5px] leading-[1.65]"
        >
            <table className="w-full border-collapse">
                <tbody>
                    {lines.map((line, idx) => (
                        <tr key={idx} className="hover:bg-subtle/40">
                            <td className="w-12 select-none border-r border-border bg-subtle/40 px-3 py-0.5 text-right text-[11px] tabular-nums text-ink-muted">
                                {idx + 1}
                            </td>
                            <td className="whitespace-pre px-4 py-0.5 text-ink">{line || ' '}</td>
                        </tr>
                    ))}
                </tbody>
            </table>
        </div>
    );
}

/**
 * Visual Blueprint, Fieldset & Global Block Builder (`T4.11`, Paraframe `frame:sjkdrretbj` & `frame:ur53ra5f86`).
 */
export default function BlueprintEditPage() {
    const props = usePage<BlueprintEditPageProps>().props;
    const isFieldset = props.schema.kind === 'fieldset';
    const isBlock = props.schema.kind === 'block';

    const [baseline, setBaseline] = React.useState<EditableSchemaDocDto>(() =>
        structuredClone(props.schema),
    );
    const [doc, setDoc] = React.useState<EditableSchemaDocDto>(() => structuredClone(props.schema));
    const [activeTab, setActiveTab] = React.useState<'layout' | 'yaml' | 'schema'>('layout');
    const [activeSectionIdx, setActiveSectionIdx] = React.useState(0);
    const [selection, setSelection] = React.useState<SelectionRef | null>(() =>
        props.schema.sections[0]?.fields.length ? { sectionIndex: 0, fieldIndex: 0 } : null,
    );
    const [libraryFilter, setLibraryFilter] = React.useState('');
    const [saving, setSaving] = React.useState(false);
    const savingRef = React.useRef(false);
    const [copiedCode, setCopiedCode] = React.useState(false);
    const [inspectorResetSeq, setInspectorResetSeq] = React.useState(0);

    // Live compiled YAML & Draft 2020-12 JSON Schema preview state
    const lastSavedPreviewRef = React.useRef({
        yaml: props.yamlPreview,
        jsonSchema: props.jsonSchema,
    });
    const [preview, setPreview] = React.useState<PreviewState>({
        valid: true,
        yaml: props.yamlPreview,
        jsonSchema: props.jsonSchema,
        errors: [],
        loading: false,
    });

    // Unsaved changes leave guard
    const [pendingNavUrl, setPendingNavUrl] = React.useState<string | null>(null);
    const bypassGuardRef = React.useRef(false);

    const isDirty = React.useMemo(
        () => JSON.stringify(doc) !== JSON.stringify(baseline),
        [baseline, doc],
    );

    const sensors = useSensors(
        useSensor(PointerSensor, { activationConstraint: { distance: 5 } }),
        useSensor(KeyboardSensor, { coordinateGetter: sortableKeyboardCoordinates }),
    );

    // Reset state if navigating to another blueprint.
    React.useEffect(() => {
        setBaseline(structuredClone(props.schema));
        setDoc(structuredClone(props.schema));
        setActiveSectionIdx(0);
        setSelection(
            props.schema.sections[0]?.fields.length ? { sectionIndex: 0, fieldIndex: 0 } : null,
        );
        lastSavedPreviewRef.current = {
            yaml: props.yamlPreview,
            jsonSchema: props.jsonSchema,
        };
        setInspectorResetSeq((seq) => seq + 1);
        setPreview({
            valid: true,
            yaml: props.yamlPreview,
            jsonSchema: props.jsonSchema,
            errors: [],
            loading: false,
        });
    }, [props.schema.key]); // eslint-disable-line react-hooks/exhaustive-deps

    // Browser beforeunload + Inertia navigation dirty guard.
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
            setPendingNavUrl(nextUrl);
        });
        return () => {
            window.removeEventListener('beforeunload', onBeforeUnload);
            removeInertia();
        };
    }, [isDirty]);

    // Errors from a refused save, kept until the schema changes: the preview knows less than the
    // save does, so a preview of the same schema must not clear them.
    const refusedSaveRef = React.useRef<{
        doc: EditableSchemaDocDto;
        errors: Array<{ path: string; message: string }>;
    } | null>(null);

    // Debounced live YAML & Draft 2020-12 JSON Schema preview via `POST /cp/blueprints/preview`.
    React.useEffect(() => {
        if (!isDirty && activeTab === 'layout') return;
        const controller = new AbortController();
        const timer = setTimeout(async () => {
            setPreview((prev) => ({ ...prev, loading: true }));
            try {
                const resp = await cpFetch(props.previewUrl, {
                    method: 'POST',
                    credentials: 'same-origin',
                    headers: buildJsonHeaders(),
                    signal: controller.signal,
                    body: JSON.stringify({
                        kind: doc.kind,
                        handle: doc.handle,
                        namespace: doc.namespace,
                        title: doc.title,
                        description: doc.description,
                        icon: doc.icon,
                        color: doc.color,
                        sections: doc.sections,
                    }),
                });
                const body = (await resp.json().catch(() => ({}))) as {
                    valid?: boolean;
                    yaml?: string;
                    jsonSchema?: Record<string, unknown>;
                    errors?: Array<{ path: string; message: string }>;
                };
                if (resp.ok) {
                    const saveErrors =
                        refusedSaveRef.current?.doc === doc ? refusedSaveRef.current.errors : null;
                    setPreview({
                        valid: Boolean(body.valid) && !saveErrors,
                        yaml: body.yaml ?? '',
                        jsonSchema: body.jsonSchema ?? {},
                        errors: saveErrors ?? body.errors ?? [],
                        loading: false,
                    });
                } else {
                    setPreview((prev) => ({ ...prev, loading: false }));
                }
            } catch (err) {
                if (err instanceof DOMException && err.name === 'AbortError') return;
                setPreview((prev) => ({ ...prev, loading: false }));
            }
        }, 260);

        return () => {
            clearTimeout(timer);
            controller.abort();
        };
    }, [activeTab, doc, isDirty, props.previewUrl]);

    const handleSave = React.useCallback(async (): Promise<boolean> => {
        if (savingRef.current || saving) return false;
        const snapshot = structuredClone(doc);
        savingRef.current = true;
        setSaving(true);
        try {
            const resp = await cpFetch(props.saveUrl, {
                method: 'PUT',
                credentials: 'same-origin',
                headers: buildJsonHeaders(),
                body: JSON.stringify({
                    kind: snapshot.kind,
                    handle: snapshot.handle,
                    namespace: snapshot.namespace,
                    title: snapshot.title,
                    description: snapshot.description,
                    icon: snapshot.icon,
                    color: snapshot.color,
                    sections: snapshot.sections,
                    expectedEtag: snapshot.etag,
                }),
            });
            const body = (await resp.json().catch(() => ({}))) as {
                ok?: boolean;
                etag?: string | null;
                yaml?: string;
                jsonSchema?: Record<string, unknown>;
                message?: string;
                errors?: Record<string, unknown>;
            };
            if (!resp.ok) {
                const normalized = normalizeValidationErrors(body.errors);
                const entries = Object.entries(normalized);
                const errs =
                    entries.length > 0
                        ? entries.map(([path, message]) => ({ path, message }))
                        : [
                              {
                                  path: 'schema',
                                  message: body.message || `Save failed (${resp.status}).`,
                              },
                          ];
                refusedSaveRef.current = { doc, errors: errs };
                setPreview((prev) => ({ ...prev, valid: false, errors: errs }));
                toast.error(body.message || 'Blueprint validation failed.');
                return false;
            }

            const savedEtag = body.etag ?? snapshot.etag;
            const savedBaseline: EditableSchemaDocDto = {
                ...snapshot,
                etag: savedEtag,
            };
            // Update `baseline` to the snapshot that was persisted, and only adopt the new
            // `etag` on `doc` so any edits typed while the save was in flight remain intact
            // and keep the editor dirty until saved again.
            setBaseline(savedBaseline);
            setDoc((current) => ({
                ...current,
                etag: savedEtag,
            }));
            setPreview((prev) => {
                const nextYaml = body.yaml ?? prev.yaml;
                const nextJsonSchema = body.jsonSchema ?? prev.jsonSchema;
                lastSavedPreviewRef.current = {
                    yaml: nextYaml,
                    jsonSchema: nextJsonSchema,
                };
                return {
                    valid: true,
                    yaml: nextYaml,
                    jsonSchema: nextJsonSchema,
                    errors: [],
                    loading: false,
                };
            });
            toast.success(body.message || `Saved "${snapshot.title}".`);
            return true;
        } catch {
            toast.error('Network error while saving schema.');
            return false;
        } finally {
            savingRef.current = false;
            setSaving(false);
        }
    }, [doc, props.saveUrl, saving]);

    useSaveScope({
        scopeId: `blueprint-edit-${doc.key}`,
        priority: 1,
        isDirty,
        isSaving: saving,
        enabled: true,
        onSave: () => {
            void handleSave();
        },
    });

    const handleDiscard = () => {
        setDoc(structuredClone(baseline));
        setInspectorResetSeq((seq) => seq + 1);
        setPreview({
            valid: true,
            yaml: lastSavedPreviewRef.current.yaml,
            jsonSchema: lastSavedPreviewRef.current.jsonSchema,
            errors: [],
            loading: false,
        });
        toast('Discarded unsaved schema changes.');
    };

    // Mutators
    const addFieldOfType = (type: FieldType, explicitSectionIdx?: number) => {
        setDoc((prev) => {
            const requestedIdx = explicitSectionIdx ?? activeSectionIdx;
            const targetIdx = Math.min(
                Math.max(0, requestedIdx),
                Math.max(0, prev.sections.length - 1),
            );
            const existingHandles = collectAllHandles(prev.sections);
            const created = defaultFieldForType(type, existingHandles);
            const nextSections = prev.sections.map((sec, idx) =>
                idx === targetIdx ? { ...sec, fields: [...sec.fields, created] } : sec,
            );
            const nextFieldIndex = nextSections[targetIdx]?.fields.length - 1;
            setSelection({ sectionIndex: targetIdx, fieldIndex: Math.max(0, nextFieldIndex) });
            return { ...prev, sections: nextSections };
        });
    };

    const addFieldsetImport = (fieldsetHandle: string) => {
        setDoc((prev) => {
            const targetIdx = Math.min(activeSectionIdx, Math.max(0, prev.sections.length - 1));
            const nextSections = prev.sections.map((sec, idx) =>
                idx === targetIdx
                    ? { ...sec, fields: [...sec.fields, { import: fieldsetHandle }] }
                    : sec,
            );
            const nextFieldIndex = nextSections[targetIdx]?.fields.length - 1;
            setSelection({ sectionIndex: targetIdx, fieldIndex: Math.max(0, nextFieldIndex) });
            return { ...prev, sections: nextSections };
        });
    };

    const addSection = () => {
        if (isFieldset) return;
        setDoc((prev) => {
            const existingKeys = new Set(prev.sections.map((s) => s.key));
            const key = uniqueHandle('section', existingKeys);
            const nextSections: EditableSectionDto[] = [
                ...prev.sections,
                {
                    key,
                    display: `Section ${prev.sections.length + 1}`,
                    placement: 'main',
                    fields: [],
                },
            ];
            setActiveSectionIdx(nextSections.length - 1);
            return { ...prev, sections: nextSections };
        });
    };

    const updateSection = (idx: number, patch: Partial<EditableSectionDto>) => {
        setDoc((prev) => ({
            ...prev,
            sections: prev.sections.map((s, i) => (i === idx ? { ...s, ...patch } : s)),
        }));
    };

    const moveSection = (idx: number, dir: -1 | 1) => {
        const nextIdx = idx + dir;
        if (nextIdx < 0 || nextIdx >= doc.sections.length) return;
        setDoc((prev) => ({
            ...prev,
            sections: arrayMove(prev.sections, idx, nextIdx),
        }));
        setActiveSectionIdx(nextIdx);
        setSelection((sel) => {
            if (!sel) return null;
            if (sel.sectionIndex === idx) return { ...sel, sectionIndex: nextIdx };
            if (sel.sectionIndex === nextIdx) return { ...sel, sectionIndex: idx };
            return sel;
        });
    };

    const removeSection = (idx: number) => {
        if (doc.sections.length <= 1) return;
        setDoc((prev) => ({
            ...prev,
            sections: prev.sections.filter((_, i) => i !== idx),
        }));
        setActiveSectionIdx(0);
        setSelection(null);
    };

    const updateSelectedEntry = (updater: (entry: EditableBlueprintFieldEntry) => EditableBlueprintFieldEntry) => {
        if (!selection) return;
        setDoc((prev) => ({
            ...prev,
            sections: prev.sections.map((sec, sIdx) =>
                sIdx === selection.sectionIndex
                    ? {
                          ...sec,
                          fields: sec.fields.map((entry, fIdx) =>
                              fIdx === selection.fieldIndex ? updater(entry) : entry,
                          ),
                      }
                    : sec,
            ),
        }));
    };

    const removeFieldAt = (sectionIndex: number, fieldIndex: number) => {
        setDoc((prev) => ({
            ...prev,
            sections: prev.sections.map((sec, sIdx) =>
                sIdx === sectionIndex
                    ? { ...sec, fields: sec.fields.filter((_, fIdx) => fIdx !== fieldIndex) }
                    : sec,
            ),
        }));
        setSelection((sel) => {
            if (!sel) return null;
            if (sel.sectionIndex === sectionIndex && sel.fieldIndex === fieldIndex) return null;
            if (sel.sectionIndex === sectionIndex && sel.fieldIndex > fieldIndex) {
                return { sectionIndex, fieldIndex: sel.fieldIndex - 1 };
            }
            return sel;
        });
    };

    const handleFieldDragEnd = (sectionIndex: number, event: DragEndEvent) => {
        const { active, over } = event;
        if (!over || active.id === over.id) return;
        const sec = doc.sections[sectionIndex];
        if (!sec) return;
        const ids = sec.fields.map((_, idx) => `sec-${sectionIndex}-field-${idx}`);
        const oldIdx = ids.indexOf(String(active.id));
        const newIdx = ids.indexOf(String(over.id));
        if (oldIdx === -1 || newIdx === -1) return;

        setDoc((prev) => ({
            ...prev,
            sections: prev.sections.map((s, sIdx) =>
                sIdx === sectionIndex ? { ...s, fields: arrayMove(s.fields, oldIdx, newIdx) } : s,
            ),
        }));
        setSelection({ sectionIndex, fieldIndex: newIdx });
    };

    const selectedEntry: EditableBlueprintFieldEntry | null = React.useMemo(() => {
        if (!selection) return null;
        return doc.sections[selection.sectionIndex]?.fields[selection.fieldIndex] ?? null;
    }, [doc.sections, selection]);

    // Group the 18 fieldtypes by category for the left library rail.
    const groupedFieldTypes = React.useMemo(() => {
        const q = libraryFilter.trim().toLowerCase();
        const groups = new Map<string, typeof props.fieldTypes>();
        for (const ft of props.fieldTypes) {
            if (
                q &&
                !ft.label.toLowerCase().includes(q) &&
                !ft.value.toLowerCase().includes(q) &&
                !ft.group.toLowerCase().includes(q)
            ) {
                continue;
            }
            const list = groups.get(ft.group) ?? [];
            list.push(ft);
            groups.set(ft.group, list);
        }
        return Array.from(groups.entries());
    }, [libraryFilter, props.fieldTypes]);

    const fieldsetsByHandle = React.useMemo(
        () => new Map(props.fieldsets.map((fs) => [fs.handle, fs])),
        [props.fieldsets],
    );

    const siblingHandles = React.useMemo(() => {
        if (!selection) return [];
        return (
            doc.sections[selection.sectionIndex]?.fields
                .filter(
                    (e, idx): e is EditableInlineFieldEntry =>
                        !isImportFieldEntry(e) &&
                        !isSchemaPresentationEntry(e) &&
                        idx !== selection.fieldIndex,
                )
                .map((e) => ({ handle: e.handle, display: e.display })) ?? []
        );
    }, [doc.sections, selection]);

    const handleCopyPreview = async (text: string) => {
        try {
            await navigator.clipboard.writeText(text);
            setCopiedCode(true);
            toast.success('Copied to clipboard.');
            setTimeout(() => setCopiedCode(false), 1800);
        } catch {
            toast.error('Unable to copy to clipboard.');
        }
    };

    const jsonSchemaString = React.useMemo(
        () => `${JSON.stringify(preview.jsonSchema, null, 2)}\n`,
        [preview.jsonSchema],
    );

    return (
        <>
            <Head title={`Blueprint · ${doc.title}`} />

            <StudioLayout
                activeSection="blueprints"
                noMainScroll
                contentClassName="p-0"
                customTopBar={({ userMenu, viewSiteLink }) => (
                    <div className="flex h-[52px] w-full flex-1 items-center justify-between gap-3">
                        <div className="flex min-w-0 items-center gap-2.5">
                            <Link
                                href={props.indexUrl}
                                className="inline-flex h-8 w-8 shrink-0 items-center justify-center rounded-sm text-ink-muted transition-colors hover:bg-subtle hover:text-ink"
                                aria-label="Back to Blueprints"
                            >
                                <ArrowLeft className="h-4 w-4" strokeWidth={1.75} />
                            </Link>
                            <div className="min-w-0">
                                <div className="flex items-center gap-2">
                                    <span className="truncate text-[14px] font-semibold text-ink">
                                        {doc.title || doc.handle}
                                    </span>
                                    <code className="hidden rounded-xs border border-border bg-subtle px-1.5 py-0.5 font-mono text-[11px] text-ink-muted md:inline">
                                        {doc.sourcePath}
                                    </code>
                                </div>
                            </div>
                        </div>

                        {/* Layout / YAML / JSON Schema Segmented Switcher (`frame:sjkdrretbj`, `frame:ur53ra5f86`) */}
                        <div
                            role="tablist"
                            aria-label="Blueprint view mode"
                            className="inline-flex items-center rounded-md border border-border bg-subtle/70 p-0.5"
                        >
                            {(
                                [
                                    { key: 'layout', label: 'Layout', icon: Layers },
                                    { key: 'yaml', label: 'YAML', icon: FileCode2 },
                                    { key: 'schema', label: 'JSON Schema', icon: Code2 },
                                ] as const
                            ).map((tab) => {
                                const Icon = tab.icon;
                                const active = activeTab === tab.key;
                                return (
                                    <button
                                        key={tab.key}
                                        type="button"
                                        role="tab"
                                        aria-selected={active}
                                        onClick={() => setActiveTab(tab.key)}
                                        className={cn(
                                            'inline-flex h-7 items-center gap-1.5 rounded-sm px-2.5 text-[12px] font-medium transition-colors cursor-pointer',
                                            active
                                                ? 'bg-surface text-ink shadow-xs'
                                                : 'text-ink-muted hover:text-ink',
                                        )}
                                    >
                                        <Icon className="h-3.5 w-3.5" strokeWidth={1.75} />
                                        <span>{tab.label}</span>
                                    </button>
                                );
                            })}
                        </div>

                        {/* Unsaved Status + Discard + Save (`⌘S`) + Avatar */}
                        <div className="flex items-center gap-2">
                            {isDirty && (
                                <div className="hidden items-center gap-2 sm:flex">
                                    <span className="inline-flex items-center gap-1.5 text-[12px] text-ink-muted">
                                        <span
                                            className="h-1.5 w-1.5 rounded-full bg-signal"
                                            aria-hidden="true"
                                        />
                                        <span>Unsaved changes</span>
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

                            <Button
                                type="button"
                                size="sm"
                                disabled={saving || !isDirty}
                                onClick={() => void handleSave()}
                                className="h-8 gap-2 text-[12.5px]"
                            >
                                <span>{saving ? 'Saving…' : 'Save blueprint'}</span>
                                <Kbd className="border-on-accent/25 bg-on-accent/15 text-on-accent">
                                    ⌘S
                                </Kbd>
                            </Button>

                            {/* The builder bar already fills a phone-width screen. */}
                            <div className="hidden md:flex">{viewSiteLink}</div>
                            {userMenu}
                        </div>
                    </div>
                )}
            >
                {activeTab === 'layout' ? (
                    <div className="flex h-[calc(100vh-52px)] w-full overflow-hidden">
                        {/* Left Fieldtype Library (All 18 Native Stoke Fieldtypes + Fieldset Imports) */}
                        <aside className="hidden w-[252px] shrink-0 flex-col border-r border-border bg-surface lg:flex">
                            <div className="border-b border-border p-3 space-y-2">
                                <div className="text-[11px] font-semibold uppercase tracking-[0.06em] text-ink-muted">
                                    Field Library ({props.fieldTypes.length})
                                </div>
                                <div className="relative">
                                    <Search
                                        className="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-ink-muted"
                                        strokeWidth={1.75}
                                    />
                                    <Input
                                        value={libraryFilter}
                                        onChange={(e) => setLibraryFilter(e.target.value)}
                                        placeholder="Filter field types…"
                                        aria-label="Filter field types"
                                        className="h-8 pl-8 text-[12px]"
                                    />
                                </div>
                            </div>

                            <div className="flex-1 space-y-4 overflow-y-auto p-3">
                                {groupedFieldTypes.map(([group, types]) => (
                                    <div key={group} className="space-y-1">
                                        <div className="px-1 text-[10.5px] font-semibold uppercase tracking-[0.06em] text-ink-muted">
                                            {group}
                                        </div>
                                        <div className="space-y-1">
                                            {types.map((ft) => (
                                                <button
                                                    key={ft.value}
                                                    type="button"
                                                    data-add-fieldtype={ft.value}
                                                    onClick={() => addFieldOfType(ft.value)}
                                                    className="group flex w-full items-center gap-2.5 rounded-md border border-transparent px-2.5 py-1.5 text-left transition-colors hover:border-border hover:bg-subtle cursor-pointer"
                                                >
                                                    <FieldTypeIcon type={ft.value} className="h-4 w-4" />
                                                    <div className="min-w-0 flex-1">
                                                        <div className="text-[12.5px] font-medium text-ink">
                                                            {ft.label}
                                                        </div>
                                                        <div className="truncate font-mono text-[10.5px] text-ink-muted">
                                                            {ft.value}
                                                        </div>
                                                    </div>
                                                    <Plus className="h-3.5 w-3.5 shrink-0 text-ink-muted opacity-0 group-hover:opacity-100 group-hover:text-ink" />
                                                </button>
                                            ))}
                                        </div>
                                    </div>
                                ))}

                                {/* Reusable Fieldset Imports */}
                                {props.fieldsets.filter((fs) => !(isFieldset && fs.handle === doc.handle))
                                    .length > 0 && (
                                    <div className="space-y-1.5 border-t border-border pt-3">
                                        <div className="flex items-center gap-1.5 px-1 text-[10.5px] font-semibold uppercase tracking-[0.06em] text-ink-muted">
                                            <Puzzle className="h-3 w-3" />
                                            <span>Import Fieldset</span>
                                        </div>
                                        <div className="space-y-1">
                                            {props.fieldsets
                                                .filter(
                                                    (fs) =>
                                                        !(isFieldset && fs.handle === doc.handle),
                                                )
                                                .map((fs) => (
                                                    <button
                                                        key={fs.handle}
                                                        type="button"
                                                        data-import-fieldset={fs.handle}
                                                        onClick={() => addFieldsetImport(fs.handle)}
                                                        className="group flex w-full items-center gap-2.5 rounded-md border border-dashed border-border px-2.5 py-1.5 text-left transition-colors hover:border-border-strong hover:bg-subtle cursor-pointer"
                                                    >
                                                        <FieldsetIcon
                                                            handle={fs.handle}
                                                            icon={fs.icon}
                                                            className="h-4 w-4"
                                                        />
                                                        <div className="min-w-0 flex-1">
                                                            <div className="truncate text-[12px] font-medium text-ink">
                                                                {fs.title}
                                                            </div>
                                                            <div className="font-mono text-[10.5px] text-ink-muted">
                                                                import: {fs.handle} ({fs.fieldCount})
                                                            </div>
                                                        </div>
                                                        <Plus className="h-3.5 w-3.5 shrink-0 text-ink-secondary" />
                                                    </button>
                                                ))}
                                        </div>
                                    </div>
                                )}
                            </div>
                        </aside>

                        {/* Center Visual Sections & 12-Column Field Canvas */}
                        <main className="flex-1 min-w-0 overflow-y-auto bg-canvas p-6">
                            <div className="mx-auto max-w-[780px] space-y-5">
                                {/* Schema Metadata Header Card */}
                                <div className="rounded-xl border border-border bg-surface p-4 space-y-3">
                                    <div className="grid gap-3 sm:grid-cols-2">
                                        <div className="space-y-1">
                                            <Label
                                                htmlFor="schema-title"
                                                className="text-[11.5px] text-ink-muted"
                                            >
                                                Schema title
                                            </Label>
                                            <Input
                                                id="schema-title"
                                                value={doc.title}
                                                onChange={(e) =>
                                                    setDoc((prev) => ({
                                                        ...prev,
                                                        title: e.target.value,
                                                    }))
                                                }
                                                className="h-8 text-[13.5px] font-semibold"
                                            />
                                        </div>
                                        <div className="space-y-1">
                                            <Label
                                                htmlFor="schema-description"
                                                className="text-[11.5px] text-ink-muted"
                                            >
                                                Description (for editors &amp; MCP)
                                            </Label>
                                            <Input
                                                id="schema-description"
                                                value={doc.description ?? ''}
                                                onChange={(e) =>
                                                    setDoc((prev) => ({
                                                        ...prev,
                                                        description: e.target.value || null,
                                                    }))
                                                }
                                                placeholder="Optional guidance…"
                                                className="h-8 text-[12.5px]"
                                            />
                                        </div>
                                    </div>

                                    <div className="flex flex-wrap items-center justify-between gap-2 border-t border-border/70 pt-2.5 text-[11.5px] text-ink-muted">
                                        <div className="flex flex-wrap items-center gap-2">
                                            <span className="rounded-xs bg-subtle px-1.5 py-0.5 font-mono text-ink">
                                                {doc.key}
                                            </span>
                                            <span>·</span>
                                            <span className="tabular-nums">
                                                Used by {props.usedByCount}
                                            </span>
                                            {isBlock && (
                                                <span className="rounded-xs border border-warning-border bg-warning-soft px-1.5 py-0.5 text-[10.5px] font-medium text-draft">
                                                    Reserved keys: id, type, enabled
                                                </span>
                                            )}
                                        </div>
                                        {!isFieldset && (
                                            <Button
                                                type="button"
                                                variant="outline"
                                                size="sm"
                                                onClick={addSection}
                                                className="h-7 gap-1 text-[11.5px]"
                                            >
                                                <Plus className="h-3 w-3" />
                                                <span>Add section</span>
                                            </Button>
                                        )}
                                    </div>
                                </div>

                                {/* Live Validation Diagnostics Banner */}
                                {preview.errors.length > 0 && (
                                    <div
                                        role="alert"
                                        className="rounded-lg border border-danger-border bg-danger-soft px-4 py-3 text-[12.5px] text-danger space-y-1"
                                    >
                                        <div className="flex items-center gap-2 font-semibold">
                                            <AlertCircle className="h-4 w-4 shrink-0" />
                                            <span>
                                                {preview.errors.length} schema{' '}
                                                {preview.errors.length === 1 ? 'issue' : 'issues'}{' '}
                                                must be resolved before saving
                                            </span>
                                        </div>
                                        <ul className="list-disc pl-6 space-y-0.5 text-[12px]">
                                            {preview.errors.map((err, i) => (
                                                <li key={i}>
                                                    <code className="font-mono text-[11px]">
                                                        {err.path}
                                                    </code>
                                                    : {err.message}
                                                </li>
                                            ))}
                                        </ul>
                                    </div>
                                )}

                                {/* Ordered Sections */}
                                {doc.sections.map((section, sIdx) => {
                                    const isActiveSection = sIdx === activeSectionIdx;
                                    const sortableIds = section.fields.map(
                                        (_, fIdx) => `sec-${sIdx}-field-${fIdx}`,
                                    );
                                    return (
                                        <section
                                            key={`${section.key}-${sIdx}`}
                                            data-builder-section={section.key}
                                            onClick={() => setActiveSectionIdx(sIdx)}
                                            className={cn(
                                                'rounded-xl border bg-surface transition-colors',
                                                isActiveSection
                                                    ? 'border-border-strong shadow-2xs'
                                                    : 'border-border',
                                            )}
                                        >
                                            {/* Section Header */}
                                            <div className="flex flex-wrap items-center justify-between gap-2 border-b border-border px-4 py-2.5">
                                                <div className="flex items-center gap-2">
                                                    {!isFieldset ? (
                                                        <>
                                                            <Input
                                                                aria-label={`Section ${sIdx + 1} display name`}
                                                                value={section.display}
                                                                onChange={(e) =>
                                                                    updateSection(sIdx, {
                                                                        display: e.target.value,
                                                                    })
                                                                }
                                                                className="h-7 w-40 text-[13px] font-semibold"
                                                            />
                                                            <Input
                                                                aria-label={`Section ${sIdx + 1} key`}
                                                                value={section.key}
                                                                onChange={(e) =>
                                                                    updateSection(sIdx, {
                                                                        key: e.target.value.toLowerCase(),
                                                                    })
                                                                }
                                                                className="h-7 w-28 font-mono text-[11.5px] text-ink-muted"
                                                            />
                                                        </>
                                                    ) : (
                                                        <span className="text-[13px] font-semibold text-ink">
                                                            Fieldset Fields
                                                        </span>
                                                    )}
                                                </div>

                                                <div className="flex items-center gap-1.5">
                                                    {!isFieldset && (
                                                        <>
                                                            <div className="inline-flex rounded-sm border border-border bg-subtle/60 p-0.5 text-[11px]">
                                                                {(['main', 'sidebar'] as const).map(
                                                                    (pl) => (
                                                                        <button
                                                                            key={pl}
                                                                            type="button"
                                                                            onClick={(e) => {
                                                                                e.stopPropagation();
                                                                                updateSection(sIdx, {
                                                                                    placement: pl,
                                                                                });
                                                                            }}
                                                                            className={cn(
                                                                                'rounded-xs px-2 py-0.5 capitalize cursor-pointer',
                                                                                section.placement ===
                                                                                    pl
                                                                                    ? 'bg-surface font-medium text-ink shadow-2xs'
                                                                                    : 'text-ink-muted hover:text-ink',
                                                                            )}
                                                                        >
                                                                            {pl}
                                                                        </button>
                                                                    ),
                                                                )}
                                                            </div>

                                                            <button
                                                                type="button"
                                                                disabled={sIdx === 0}
                                                                aria-label="Move section up"
                                                                onClick={(e) => {
                                                                    e.stopPropagation();
                                                                    moveSection(sIdx, -1);
                                                                }}
                                                                className="inline-flex h-7 w-7 items-center justify-center rounded-xs text-ink-muted hover:bg-subtle hover:text-ink disabled:opacity-30 cursor-pointer"
                                                            >
                                                                <ArrowUp className="h-3.5 w-3.5" />
                                                            </button>
                                                            <button
                                                                type="button"
                                                                disabled={
                                                                    sIdx === doc.sections.length - 1
                                                                }
                                                                aria-label="Move section down"
                                                                onClick={(e) => {
                                                                    e.stopPropagation();
                                                                    moveSection(sIdx, 1);
                                                                }}
                                                                className="inline-flex h-7 w-7 items-center justify-center rounded-xs text-ink-muted hover:bg-subtle hover:text-ink disabled:opacity-30 cursor-pointer"
                                                            >
                                                                <ArrowDown className="h-3.5 w-3.5" />
                                                            </button>
                                                            {doc.sections.length > 1 && (
                                                                <button
                                                                    type="button"
                                                                    aria-label={`Delete section ${section.display}`}
                                                                    onClick={(e) => {
                                                                        e.stopPropagation();
                                                                        removeSection(sIdx);
                                                                    }}
                                                                    className="inline-flex h-7 w-7 items-center justify-center rounded-xs text-ink-muted hover:bg-danger-soft hover:text-danger cursor-pointer"
                                                                >
                                                                    <Trash2 className="h-3.5 w-3.5" />
                                                                </button>
                                                            )}
                                                        </>
                                                    )}
                                                </div>
                                            </div>

                                            {/* 12-Column Sortable Field Grid */}
                                            <div className="p-4">
                                                {section.fields.length === 0 ? (
                                                    <div className="flex flex-col items-center justify-center gap-2 rounded-lg border border-dashed border-border bg-subtle/30 py-8 text-center">
                                                        <p className="text-[12.5px] text-ink-muted">
                                                            Click any field type in the left library
                                                            to add it to{' '}
                                                            <strong className="font-medium text-ink">
                                                                {section.display}
                                                            </strong>
                                                            .
                                                        </p>
                                                        <Button
                                                            type="button"
                                                            variant="outline"
                                                            size="sm"
                                                            onClick={(e) => {
                                                                e.stopPropagation();
                                                                setActiveSectionIdx(sIdx);
                                                                addFieldOfType('text', sIdx);
                                                            }}
                                                            className="h-7 gap-1 text-[11.5px]"
                                                        >
                                                            <Plus className="h-3 w-3" />
                                                            <span>Add text field</span>
                                                        </Button>
                                                    </div>
                                                ) : (
                                                    <DndContext
                                                        sensors={sensors}
                                                        collisionDetection={closestCenter}
                                                        onDragEnd={(ev) =>
                                                            handleFieldDragEnd(sIdx, ev)
                                                        }
                                                    >
                                                        <SortableContext
                                                            items={sortableIds}
                                                            strategy={verticalListSortingStrategy}
                                                        >
                                                            <div className="grid grid-cols-12 gap-2.5">
                                                                {section.fields.map(
                                                                    (entry, fIdx) => {
                                                                        const tileId = `sec-${sIdx}-field-${fIdx}`;
                                                                        const isSel =
                                                                            selection?.sectionIndex ===
                                                                                sIdx &&
                                                                            selection?.fieldIndex ===
                                                                                fIdx;
                                                                        return (
                                                                            <SortableFieldTile
                                                                                key={tileId}
                                                                                id={tileId}
                                                                                entry={entry}
                                                                                selected={isSel}
                                                                                isBlock={isBlock}
                                                                                fieldset={
                                                                                    isImportFieldEntry(
                                                                                        entry,
                                                                                    )
                                                                                        ? fieldsetsByHandle.get(
                                                                                              entry.import,
                                                                                          )
                                                                                        : undefined
                                                                                }
                                                                                onSelect={() => {
                                                                                    setActiveSectionIdx(
                                                                                        sIdx,
                                                                                    );
                                                                                    setSelection({
                                                                                        sectionIndex:
                                                                                            sIdx,
                                                                                        fieldIndex:
                                                                                            fIdx,
                                                                                    });
                                                                                }}
                                                                                onRemove={() =>
                                                                                    removeFieldAt(
                                                                                        sIdx,
                                                                                        fIdx,
                                                                                    )
                                                                                }
                                                                            />
                                                                        );
                                                                    },
                                                                )}
                                                            </div>
                                                        </SortableContext>
                                                    </DndContext>
                                                )}
                                            </div>
                                        </section>
                                    );
                                })}
                            </div>
                        </main>

                        {/* Right Field / Import Config Inspector (`340px`, `frame:sjkdrretbj`) */}
                        <aside className="hidden w-[340px] shrink-0 flex-col border-l border-border bg-surface md:flex">
                            <div className="flex h-11 shrink-0 items-center justify-between border-b border-border px-4">
                                <span className="text-[11.5px] font-semibold uppercase tracking-[0.06em] text-ink-muted">
                                    {selectedEntry
                                        ? isImportFieldEntry(selectedEntry)
                                            ? 'Fieldset Import'
                                            : isSchemaPresentationEntry(selectedEntry)
                                              ? 'Layout Item'
                                              : 'Field Config'
                                        : 'Inspector'}
                                </span>
                                {selection && selectedEntry && (
                                    <button
                                        type="button"
                                        onClick={() =>
                                            removeFieldAt(
                                                selection.sectionIndex,
                                                selection.fieldIndex,
                                            )
                                        }
                                        className="inline-flex items-center gap-1 rounded-xs px-1.5 py-0.5 text-[11.5px] font-medium text-danger hover:bg-danger-soft cursor-pointer"
                                    >
                                        <Trash2 className="h-3 w-3" />
                                        <span>Remove</span>
                                    </button>
                                )}
                            </div>

                            <div className="flex-1 space-y-4 overflow-y-auto p-4">
                                {!selectedEntry ? (
                                    <div className="flex h-full flex-col items-center justify-center text-center text-[12.5px] text-ink-muted">
                                        Select a field tile or fieldset import to configure its
                                        handle, width, validation, and conditions.
                                    </div>
                                ) : isSchemaPresentationEntry(selectedEntry) ? (
                                    <div className="space-y-3 text-xs text-ink-secondary">
                                        <div className="font-medium capitalize text-ink">
                                            {selectedEntry.presentation}
                                        </div>
                                        {selectedEntry.text && <p>{selectedEntry.text}</p>}
                                        <p className="text-ink-muted">
                                            Presentation layout items are configured in YAML or the
                                            Form Builder.
                                        </p>
                                    </div>
                                ) : isImportFieldEntry(selectedEntry) ? (
                                    <div className="space-y-4">
                                        <div className="space-y-1.5">
                                            <Label htmlFor="inspect-import-handle">
                                                Imported Fieldset
                                            </Label>
                                            <select
                                                id="inspect-import-handle"
                                                value={selectedEntry.import}
                                                onChange={(e) =>
                                                    updateSelectedEntry((cur) =>
                                                        isImportFieldEntry(cur)
                                                            ? { ...cur, import: e.target.value }
                                                            : cur,
                                                    )
                                                }
                                                className="flex h-9 w-full rounded-md border border-border bg-surface px-2.5 text-[13px] text-ink focus:border-border-focus focus:outline-none"
                                            >
                                                {props.fieldsets.map((fs) => (
                                                    <option key={fs.handle} value={fs.handle}>
                                                        {fs.title} ({fs.handle})
                                                    </option>
                                                ))}
                                            </select>
                                        </div>

                                        <div className="space-y-1.5">
                                            <Label htmlFor="inspect-import-prefix">
                                                Handle prefix (optional)
                                            </Label>
                                            <Input
                                                id="inspect-import-prefix"
                                                value={selectedEntry.prefix ?? ''}
                                                onChange={(e) =>
                                                    updateSelectedEntry((cur) =>
                                                        isImportFieldEntry(cur)
                                                            ? {
                                                                  ...cur,
                                                                  prefix:
                                                                      e.target.value.trim() ||
                                                                      undefined,
                                                              }
                                                            : cur,
                                                    )
                                                }
                                                placeholder="e.g. og_"
                                                className="h-8 font-mono text-[12.5px]"
                                            />
                                            <p className="text-[11.5px] text-ink-muted">
                                                Prepended to every imported field handle and
                                                scope-relative condition.
                                            </p>
                                        </div>
                                    </div>
                                ) : (
                                    <FieldConfigInspector
                                        fieldKey={
                                            selection
                                                ? `${selection.sectionIndex}:${selection.fieldIndex}:${inspectorResetSeq}`
                                                : `none:${inspectorResetSeq}`
                                        }
                                        field={selectedEntry}
                                        isBlock={isBlock}
                                        fieldTypes={props.fieldTypes}
                                        blocks={props.blocks}
                                        collections={props.collections}
                                        taxonomies={props.taxonomies}
                                        siblingHandles={siblingHandles}
                                        onChange={(patch) =>
                                            updateSelectedEntry((cur) =>
                                                !isImportFieldEntry(cur) &&
                                                !isSchemaPresentationEntry(cur)
                                                    ? { ...cur, ...patch }
                                                    : cur,
                                            )
                                        }
                                    />
                                )}
                            </div>
                        </aside>
                    </div>
                ) : (
                    /* Live YAML / Draft 2020-12 JSON Schema Preview Tabs (`frame:ur53ra5f86`) */
                    <div className="h-[calc(100vh-52px)] overflow-y-auto bg-canvas p-6">
                        <div className="mx-auto max-w-[960px] space-y-4">
                            <div className="flex flex-wrap items-center justify-between gap-3 rounded-lg border border-border bg-surface px-4 py-3">
                                <div className="flex items-center gap-3">
                                    <code className="font-mono text-[12.5px] font-medium text-ink">
                                        {activeTab === 'yaml'
                                            ? doc.sourcePath
                                            : `stoke://schemas/blueprints/${doc.key}`}
                                    </code>
                                    {preview.loading ? (
                                        <span className="inline-flex items-center gap-1.5 text-[11.5px] text-ink-muted">
                                            <Loader2 className="h-3 w-3 animate-spin text-signal-strong" />
                                            <span>Compiling…</span>
                                        </span>
                                    ) : preview.valid ? (
                                        <span className="inline-flex items-center gap-1 rounded-xs border border-published/30 bg-published/10 px-2 py-0.5 text-[11px] font-medium text-published">
                                            <CheckCircle2 className="h-3 w-3" />
                                            <span>
                                                {activeTab === 'yaml'
                                                    ? 'Valid YAML 1.2'
                                                    : 'Valid Draft 2020-12 Schema'}
                                            </span>
                                        </span>
                                    ) : (
                                        <span className="inline-flex items-center gap-1 rounded-xs border border-danger-border bg-danger-soft px-2 py-0.5 text-[11px] font-medium text-danger">
                                            <AlertCircle className="h-3 w-3" />
                                            <span>
                                                {preview.errors.length}{' '}
                                                {preview.errors.length === 1 ? 'error' : 'errors'}
                                            </span>
                                        </span>
                                    )}
                                </div>

                                <Button
                                    type="button"
                                    variant="outline"
                                    size="sm"
                                    onClick={() =>
                                        void handleCopyPreview(
                                            activeTab === 'yaml' ? preview.yaml : jsonSchemaString,
                                        )
                                    }
                                    className="h-7 gap-1.5 text-[12px]"
                                >
                                    {copiedCode ? (
                                        <Check className="h-3.5 w-3.5 text-published" />
                                    ) : (
                                        <Copy className="h-3.5 w-3.5" />
                                    )}
                                    <span>{copiedCode ? 'Copied' : 'Copy'}</span>
                                </Button>
                            </div>

                            {preview.errors.length > 0 && (
                                <div
                                    role="alert"
                                    className="rounded-lg border border-danger-border bg-danger-soft px-4 py-3 text-[12.5px] text-danger space-y-1"
                                >
                                    {preview.errors.map((err, i) => (
                                        <div key={i}>
                                            <code className="font-mono text-[11px]">
                                                {err.path}
                                            </code>
                                            : {err.message}
                                        </div>
                                    ))}
                                </div>
                            )}

                            <LineNumberedCode
                                testId={
                                    activeTab === 'yaml'
                                        ? 'blueprint-yaml-preview'
                                        : 'blueprint-json-schema-preview'
                                }
                                code={activeTab === 'yaml' ? preview.yaml : jsonSchemaString}
                            />
                        </div>
                    </div>
                )}

                {/* Unsaved Changes Leave Dialog (`480px`, no blur) */}
                <AlertDialog
                    open={Boolean(pendingNavUrl)}
                    onOpenChange={(open) => {
                        if (!open) setPendingNavUrl(null);
                    }}
                >
                    <AlertDialogContent>
                        <AlertDialogHeader>
                            <AlertDialogTitle>Leave with unsaved schema changes?</AlertDialogTitle>
                            <AlertDialogDescription>
                                You have unsaved edits to{' '}
                                <strong className="font-medium text-ink">{doc.title}</strong>. Save
                                before leaving or discard them.
                            </AlertDialogDescription>
                        </AlertDialogHeader>
                        <AlertDialogFooter className="sm:justify-between">
                            <button
                                type="button"
                                onClick={() => {
                                    const target = pendingNavUrl;
                                    setPendingNavUrl(null);
                                    if (!target) return;
                                    bypassGuardRef.current = true;
                                    router.visit(target, {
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
                                            const ok = await handleSave();
                                            if (ok && pendingNavUrl) {
                                                const target = pendingNavUrl;
                                                setPendingNavUrl(null);
                                                bypassGuardRef.current = true;
                                                router.visit(target, {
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
        </>
    );
}

// ============================================================================
// Right-Hand Field Configuration Inspector
// ============================================================================

interface OptionRowDraft {
    uid: number;
    key: string;
    label: string;
}

function FieldConfigInspector({
    fieldKey,
    field,
    isBlock,
    fieldTypes,
    blocks,
    collections,
    taxonomies,
    siblingHandles,
    onChange,
}: {
    fieldKey: string;
    field: EditableInlineFieldEntry;
    isBlock: boolean;
    fieldTypes: BlueprintEditPayload['fieldTypes'];
    blocks: BlueprintEditPayload['blocks'];
    collections: BlueprintEditPayload['collections'];
    taxonomies: BlueprintEditPayload['taxonomies'];
    siblingHandles: Array<{ handle: string; display: string }>;
    onChange: (patch: Partial<EditableInlineFieldEntry>) => void;
}) {
    const config = React.useMemo(() => field.config ?? {}, [field.config]);
    const updateConfig = React.useCallback(
        (key: string, val: unknown) => {
            const next = { ...config };
            if (val === undefined || val === '' || (Array.isArray(val) && val.length === 0)) {
                delete next[key];
            } else {
                next[key] = val;
            }
            onChange({ config: next });
        },
        [config, onChange],
    );

    const toggleStringInConfigArray = (key: string, value: string) => {
        const current = Array.isArray(config[key])
            ? (config[key] as unknown[]).filter((v): v is string => typeof v === 'string')
            : [];
        const next = current.includes(value)
            ? current.filter((v) => v !== value)
            : [...current, value];
        updateConfig(key, next);
    };

    // Parse simple `equals` condition for visual `show_when` editor
    const equalsCond =
        field.show_when &&
        typeof field.show_when === 'object' &&
        'equals' in field.show_when &&
        field.show_when.equals &&
        typeof field.show_when.equals === 'object'
            ? (field.show_when.equals as { field?: string; value?: unknown })
            : null;

    // Maintain ordered option rows locally so renaming a key to an existing key never silently
    // merges/deletes two options while typing; commit to `config.options` only when keys are unique.
    const nextOptionUidRef = React.useRef(1);
    const toOptionRows = React.useCallback((raw: unknown): OptionRowDraft[] => {
        if (raw && typeof raw === 'object' && !Array.isArray(raw)) {
            return Object.entries(raw as Record<string, unknown>).map(([k, v]) => ({
                uid: nextOptionUidRef.current++,
                key: k,
                label: String(v),
            }));
        }
        return [];
    }, []);

    const configOptionsJson = React.useMemo(
        () => JSON.stringify(config.options ?? null),
        [config.options],
    );
    const [optionRows, setOptionRows] = React.useState<OptionRowDraft[]>(() =>
        toOptionRows(config.options),
    );
    const lastSyncedRef = React.useRef({ fieldKey, optionsJson: configOptionsJson });

    React.useEffect(() => {
        if (
            lastSyncedRef.current.fieldKey !== fieldKey ||
            lastSyncedRef.current.optionsJson !== configOptionsJson
        ) {
            lastSyncedRef.current = { fieldKey, optionsJson: configOptionsJson };
            setOptionRows(toOptionRows(config.options));
        }
    }, [config.options, configOptionsJson, fieldKey, toOptionRows]);

    const duplicateOptionKeys = React.useMemo(() => {
        const counts = new Map<string, number>();
        for (const row of optionRows) {
            counts.set(row.key, (counts.get(row.key) ?? 0) + 1);
        }
        const dupes = new Set<string>();
        for (const [k, count] of counts) {
            if (count > 1) dupes.add(k);
        }
        return dupes;
    }, [optionRows]);

    const applyOptionRows = (nextRows: OptionRowDraft[]) => {
        setOptionRows(nextRows);
        const seen = new Set<string>();
        for (const row of nextRows) {
            if (seen.has(row.key)) {
                return;
            }
            seen.add(row.key);
        }
        const nextObj: Record<string, string> = {};
        for (const row of nextRows) {
            nextObj[row.key] = row.label;
        }
        lastSyncedRef.current = { fieldKey, optionsJson: JSON.stringify(nextObj) };
        updateConfig('options', nextObj);
    };

    const isReserved = isBlock && RESERVED_BLOCK_HANDLES.has(field.handle);

    return (
        <div className="space-y-4">
            <div className="space-y-1.5">
                <Label htmlFor="field-cfg-display" className="text-[12px]">
                    Display label
                </Label>
                <Input
                    id="field-cfg-display"
                    value={field.display}
                    onChange={(e) => onChange({ display: e.target.value })}
                    className="h-8 text-[13px]"
                />
            </div>

            <div className="space-y-1.5">
                <Label htmlFor="field-cfg-handle" className="text-[12px]">
                    Handle
                </Label>
                <Input
                    id="field-cfg-handle"
                    value={field.handle}
                    onChange={(e) => onChange({ handle: e.target.value.toLowerCase() })}
                    className={cn('h-8 font-mono text-[12.5px]', isReserved && 'border-danger')}
                />
                {isReserved && (
                    <p className="text-[11px] font-medium text-danger">
                        &ldquo;{field.handle}&rdquo; is reserved for the Replicator block envelope.
                    </p>
                )}
            </div>

            <div className="space-y-1.5">
                <Label htmlFor="field-cfg-type" className="text-[12px]">
                    Field type
                </Label>
                <div className="relative">
                    <FieldTypeIcon
                        type={field.type}
                        className="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 text-ink-secondary"
                    />
                    <select
                        id="field-cfg-type"
                        value={field.type}
                        onChange={(e) => {
                            const nextType = e.target.value as FieldType;
                            if (nextType === field.type) return;
                            onChange({
                                type: nextType,
                                config: sanitizeConfigForFieldType(config, nextType),
                            });
                        }}
                        className="flex h-8 w-full rounded-md border border-border bg-surface pl-8 pr-2.5 text-[12.5px] text-ink focus:border-border-focus focus:outline-none"
                    >
                        {fieldTypes.map((ft) => (
                            <option key={ft.value} value={ft.value}>
                                {ft.label} ({ft.value})
                            </option>
                        ))}
                    </select>
                </div>
            </div>

            <div className="space-y-1.5">
                <Label htmlFor="field-cfg-instructions" className="text-[12px]">
                    Instructions
                </Label>
                <Textarea
                    id="field-cfg-instructions"
                    rows={2}
                    value={field.instructions ?? ''}
                    onChange={(e) => onChange({ instructions: e.target.value || null })}
                    placeholder="Guidance shown below this field…"
                    className="text-[12.5px]"
                />
            </div>

            {/* 12-Column Width Picker */}
            <div className="space-y-1.5">
                <Label className="text-[12px]">Width</Label>
                <div className="grid grid-cols-6 gap-1">
                    {WIDTH_OPTIONS.map((w) => {
                        const active = (field.width ?? 100) === w;
                        return (
                            <button
                                key={w}
                                type="button"
                                aria-pressed={active}
                                onClick={() => onChange({ width: w })}
                                className={cn(
                                    'h-7 rounded-xs border font-mono text-[11px] tabular-nums transition-colors cursor-pointer',
                                    active
                                        ? 'border-border-accent-soft bg-accent-soft font-semibold text-ink'
                                        : 'border-border bg-surface text-ink-secondary hover:bg-subtle',
                                )}
                            >
                                {w}
                            </button>
                        );
                    })}
                </div>
            </div>

            {/* Required & Localizable Switches */}
            <div className="space-y-2.5 rounded-md border border-border bg-subtle/40 p-3">
                <div className="flex items-center justify-between gap-2">
                    <Label htmlFor="field-cfg-required" className="text-[12.5px] cursor-pointer">
                        Required
                    </Label>
                    <Switch
                        id="field-cfg-required"
                        checked={Boolean(field.required)}
                        onCheckedChange={(checked) => onChange({ required: checked })}
                    />
                </div>
                <div className="flex items-center justify-between gap-2">
                    <Label htmlFor="field-cfg-localizable" className="text-[12.5px] cursor-pointer">
                        Localizable per site
                    </Label>
                    <Switch
                        id="field-cfg-localizable"
                        checked={Boolean(field.localizable)}
                        onCheckedChange={(checked) => onChange({ localizable: checked })}
                    />
                </div>
            </div>

            {/* Field-type-specific Configuration */}
            {(field.type === 'replicator' || field.type === 'aesop') && (
                <div className="space-y-2 border-t border-border pt-3">
                    <Label className="text-[12px]">
                        {field.type === 'replicator' ? 'Allowed Blocks' : 'Inline Aesop Sets'}
                    </Label>
                    {blocks.length === 0 ? (
                        <p className="text-[11.5px] text-ink-muted">
                            No global blocks defined under <code className="font-mono">blocks/</code>.
                        </p>
                    ) : (
                        <div className="space-y-1">
                            {blocks.map((blk) => {
                                const configKey = field.type === 'replicator' ? 'blocks' : 'sets';
                                const selected = Array.isArray(config[configKey])
                                    ? (config[configKey] as unknown[]).includes(blk.handle)
                                    : false;
                                return (
                                    <label
                                        key={blk.handle}
                                        className="flex items-center gap-2 rounded-xs px-2 py-1 text-[12px] hover:bg-subtle cursor-pointer"
                                    >
                                        <input
                                            type="checkbox"
                                            checked={selected}
                                            onChange={() =>
                                                toggleStringInConfigArray(configKey, blk.handle)
                                            }
                                            className="accent-signal"
                                        />
                                        <span className="font-medium text-ink">{blk.title}</span>
                                        <code className="ml-auto font-mono text-[10.5px] text-ink-muted">
                                            {blk.handle}
                                        </code>
                                    </label>
                                );
                            })}
                        </div>
                    )}
                </div>
            )}

            {field.type === 'entries' && collections.length > 0 && (
                <div className="space-y-2 border-t border-border pt-3">
                    <Label className="text-[12px]">Target Collections</Label>
                    <div className="space-y-1">
                        {collections.map((col) => {
                            const selected = Array.isArray(config.collections)
                                ? (config.collections as unknown[]).includes(col.handle)
                                : false;
                            return (
                                <label
                                    key={col.handle}
                                    className="flex items-center gap-2 rounded-xs px-2 py-1 text-[12px] hover:bg-subtle cursor-pointer"
                                >
                                    <input
                                        type="checkbox"
                                        checked={selected}
                                        onChange={() =>
                                            toggleStringInConfigArray('collections', col.handle)
                                        }
                                        className="accent-signal"
                                    />
                                    <span className="text-ink">{col.title}</span>
                                </label>
                            );
                        })}
                    </div>
                </div>
            )}

            {field.type === 'terms' && taxonomies.length > 0 && (
                <div className="space-y-2 border-t border-border pt-3">
                    <Label className="text-[12px]">Target Taxonomies</Label>
                    <div className="space-y-1">
                        {taxonomies.map((tax) => {
                            const selected = Array.isArray(config.taxonomies)
                                ? (config.taxonomies as unknown[]).includes(tax.handle)
                                : false;
                            return (
                                <label
                                    key={tax.handle}
                                    className="flex items-center gap-2 rounded-xs px-2 py-1 text-[12px] hover:bg-subtle cursor-pointer"
                                >
                                    <input
                                        type="checkbox"
                                        checked={selected}
                                        onChange={() =>
                                            toggleStringInConfigArray('taxonomies', tax.handle)
                                        }
                                        className="accent-signal"
                                    />
                                    <span className="text-ink">{tax.title}</span>
                                </label>
                            );
                        })}
                    </div>
                </div>
            )}

            {field.type === 'asset' && (
                <div className="space-y-2.5 border-t border-border pt-3">
                    <div className="space-y-1">
                        <Label htmlFor="asset-cfg-folder" className="text-[12px]">
                            Default folder
                        </Label>
                        <Input
                            id="asset-cfg-folder"
                            value={typeof config.folder === 'string' ? config.folder : ''}
                            onChange={(e) => updateConfig('folder', e.target.value.trim())}
                            placeholder="e.g. images/2026"
                            className="h-8 font-mono text-[12px]"
                        />
                    </div>
                    <div className="space-y-1">
                        <Label htmlFor="asset-cfg-max" className="text-[12px]">
                            Max files (1 = single, &gt;1 = gallery)
                        </Label>
                        <Input
                            id="asset-cfg-max"
                            type="number"
                            min={1}
                            value={typeof config.max_files === 'number' ? config.max_files : 1}
                            onChange={(e) => {
                                const parsed = Number.parseInt(e.target.value, 10);
                                updateConfig(
                                    'max_files',
                                    Number.isFinite(parsed) && parsed > 0 ? parsed : undefined,
                                );
                            }}
                            className="h-8 text-[12.5px]"
                        />
                    </div>
                </div>
            )}

            {(field.type === 'select' || field.type === 'checkboxes') && (
                <div className="space-y-2 border-t border-border pt-3">
                    <div className="flex items-center justify-between">
                        <Label className="text-[12px]">Options</Label>
                        <button
                            type="button"
                            onClick={() => {
                                const existingKeys = new Set(optionRows.map((r) => r.key));
                                let n = optionRows.length + 1;
                                while (existingKeys.has(`option_${n}`)) {
                                    n += 1;
                                }
                                applyOptionRows([
                                    ...optionRows,
                                    {
                                        uid: nextOptionUidRef.current++,
                                        key: `option_${n}`,
                                        label: `Option ${n}`,
                                    },
                                ]);
                            }}
                            className="text-[11.5px] font-medium text-ink underline decoration-signal-strong underline-offset-2 hover:decoration-signal cursor-pointer"
                        >
                            + Add option
                        </button>
                    </div>
                    <div className="space-y-1.5">
                        {optionRows.map((row, idx) => {
                            const isDuplicateKey = duplicateOptionKeys.has(row.key);
                            return (
                                <div key={row.uid} className="flex items-center gap-1.5">
                                    <Input
                                        value={row.key}
                                        aria-label={`Option ${idx + 1} key`}
                                        aria-invalid={isDuplicateKey || undefined}
                                        onChange={(e) => {
                                            const nextKey = e.target.value;
                                            applyOptionRows(
                                                optionRows.map((r, i) =>
                                                    i === idx ? { ...r, key: nextKey } : r,
                                                ),
                                            );
                                        }}
                                        className={cn(
                                            'h-7 w-24 font-mono text-[11px]',
                                            isDuplicateKey && 'border-danger',
                                        )}
                                    />
                                    <Input
                                        value={row.label}
                                        aria-label={`Option ${idx + 1} label`}
                                        onChange={(e) => {
                                            const nextLabel = e.target.value;
                                            applyOptionRows(
                                                optionRows.map((r, i) =>
                                                    i === idx ? { ...r, label: nextLabel } : r,
                                                ),
                                            );
                                        }}
                                        className="h-7 flex-1 text-[12px]"
                                    />
                                </div>
                            );
                        })}
                    </div>
                    {duplicateOptionKeys.size > 0 && (
                        <p role="alert" className="text-[11px] font-medium text-danger">
                            Option keys must be unique (duplicate:{' '}
                            {Array.from(duplicateOptionKeys)
                                .map((k) => `"${k}"`)
                                .join(', ')}
                            ).
                        </p>
                    )}
                </div>
            )}

            {/* Simple Conditional Visibility (`show_when`) */}
            {siblingHandles.length > 0 && (
                <div className="space-y-2 border-t border-border pt-3">
                    <div className="flex items-center justify-between">
                        <Label htmlFor="field-cfg-cond" className="text-[12px]">
                            Conditional visibility
                        </Label>
                        <Switch
                            id="field-cfg-cond"
                            checked={Boolean(equalsCond)}
                            onCheckedChange={(checked) => {
                                if (checked) {
                                    onChange({
                                        show_when: {
                                            equals: {
                                                field: siblingHandles[0].handle,
                                                value: true,
                                            },
                                        },
                                    });
                                } else {
                                    onChange({ show_when: null });
                                }
                            }}
                        />
                    </div>
                    {equalsCond && (
                        <div className="space-y-2 rounded-md border border-border bg-subtle/40 p-2.5">
                            <div className="text-[11px] text-ink-muted">Show when field equals:</div>
                            <select
                                aria-label="Condition target field"
                                value={equalsCond.field ?? siblingHandles[0].handle}
                                onChange={(e) =>
                                    onChange({
                                        show_when: {
                                            equals: {
                                                field: e.target.value,
                                                value: equalsCond.value ?? true,
                                            },
                                        },
                                    })
                                }
                                className="flex h-7 w-full rounded-sm border border-border bg-surface px-2 text-[12px] text-ink"
                            >
                                {siblingHandles.map((s) => (
                                    <option key={s.handle} value={s.handle}>
                                        {s.display} ({s.handle})
                                    </option>
                                ))}
                            </select>
                            <Input
                                aria-label="Condition expected value"
                                value={String(equalsCond.value ?? '')}
                                onChange={(e) => {
                                    const raw = e.target.value;
                                    const parsed =
                                        raw === 'true' ? true : raw === 'false' ? false : raw;
                                    onChange({
                                        show_when: {
                                            equals: {
                                                field: equalsCond.field ?? siblingHandles[0].handle,
                                                value: parsed,
                                            },
                                        },
                                    });
                                }}
                                placeholder="true or expected string"
                                className="h-7 font-mono text-[11.5px]"
                            />
                        </div>
                    )}
                </div>
            )}
        </div>
    );
}
