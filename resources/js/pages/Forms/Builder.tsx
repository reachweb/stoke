import * as React from 'react';
import { arrayMove } from '@dnd-kit/sortable';
import { Head, usePage } from '@inertiajs/react';
import { toast } from 'sonner';
import {
    FormFieldInspector,
    type BuilderInspectorItem,
} from '@/components/forms/FormFieldInspector';
import { FormPalette, type PaletteTileDef } from '@/components/forms/FormPalette';
import {
    FormPreviewCanvas,
    type BuilderCanvasItem,
} from '@/components/forms/FormPreviewCanvas';
import { FormWorkspaceHeader } from '@/components/forms/FormWorkspaceHeader';
import { UnsavedChangesDialog } from '@/components/forms/UnsavedChangesDialog';
import {
    Dialog,
    DialogContent,
    DialogDescription,
    DialogHeader,
    DialogTitle,
} from '@/components/ui/dialog';
import { useSaveScope } from '@/hooks/useHotkeys';
import { useUnsavedChangesGuard } from '@/hooks/useUnsavedChangesGuard';
import { StudioLayout } from '@/layouts/StudioLayout';
import { buildJsonHeaders, cpFetch, sanitizeRelativeCpPrefix } from '@/lib/csrf';
import { cn } from '@/lib/utils';
import {
    isPresentationFieldEntry,
    type EditableFormBlueprintDto,
    type FormInlineFieldDto,
    type FormWorkspaceHeaderDto,
} from '@/types/forms';
import { isImportFieldEntry } from '@/types/schemaBuilder';
import type { SharedPageProps } from '@/types/inertia';

export interface FormBuilderProps {
    workspace: FormWorkspaceHeaderDto;
    blueprint: EditableFormBlueprintDto;
    initialYaml: string;
    initialJsonSchema: Record<string, unknown>;
}

/**
 * 3-Panel Visual Form Builder (`T11.6`), implementing Paraframe `F4` (light, `frame:8thudjd3ku`)
 * and `F5` (dark, `frame:zdd5cm8bml`):
 * - Collapsed 56px Studio Rail + shared 52px Form Workspace Top Bar
 * - Left 236px searchable 2-column Field Palette
 * - Center live interactive-preview Form Card on a 12-col `@dnd-kit` grid
 * - Right 336px Field Inspector + live YAML / Draft 2020-12 JSON Schema modal
 * - Atomic save via `PUT /cp/forms/{handle}/blueprint` with ETag conflict guard & `Cmd+S`
 */
export default function FormBuilder({
    workspace,
    blueprint,
    initialYaml,
    initialJsonSchema,
}: FormBuilderProps) {
    const page = usePage<SharedPageProps>();
    const cpPrefix = sanitizeRelativeCpPrefix(page.props.brand?.cpPrefix ?? '/cp');

    const initialItems: BuilderCanvasItem[] = React.useMemo(() => {
        const mainSection = blueprint.sections[0];
        if (!mainSection) return [];
        return mainSection.fields as unknown as BuilderCanvasItem[];
    }, [blueprint.sections]);

    const [items, setItems] = React.useState<BuilderCanvasItem[]>(initialItems);
    const [selectedIndex, setSelectedIndex] = React.useState<number | null>(
        initialItems.length > 0 ? 0 : null,
    );
    const [etag, setEtag] = React.useState<string | null>(blueprint.etag ?? null);
    const [dirty, setDirty] = React.useState(false);
    const [saving, setSaving] = React.useState(false);

    const [previewOpen, setPreviewOpen] = React.useState(false);
    const [previewTab, setPreviewTab] = React.useState<'yaml' | 'schema'>('yaml');
    const [previewYaml, setPreviewYaml] = React.useState(initialYaml);
    const [previewSchema, setPreviewSchema] = React.useState<Record<string, unknown>>(
        initialJsonSchema,
    );
    const [previewLoading, setPreviewLoading] = React.useState(false);

    const allInlineFields: FormInlineFieldDto[] = React.useMemo(
        () =>
            items.filter(
                (it): it is FormInlineFieldDto =>
                    !isPresentationFieldEntry(it) && !isImportFieldEntry(it),
            ),
        [items],
    );

    const buildPayload = React.useCallback(
        () => ({
            title: blueprint.title,
            description: blueprint.description ?? null,
            sections: [
                {
                    key: blueprint.sections[0]?.key ?? 'main',
                    display: blueprint.sections[0]?.display ?? 'Fields',
                    placement: blueprint.sections[0]?.placement ?? 'main',
                    fields: items,
                },
                ...blueprint.sections.slice(1),
            ],
            expectedEtag: etag,
        }),
        [blueprint.description, blueprint.sections, blueprint.title, etag, items],
    );

    const handleSave = React.useCallback(async () => {
        if (!workspace.canManage || saving) return;
        setSaving(true);
        try {
            const resp = await cpFetch(`${cpPrefix}/forms/${workspace.handle}/blueprint`, {
                method: 'PUT',
                headers: buildJsonHeaders(),
                body: JSON.stringify(buildPayload()),
            });
            const data = (await resp.json().catch(() => ({}))) as {
                ok?: boolean;
                etag?: string;
                yaml?: string;
                jsonSchema?: Record<string, unknown>;
                message?: string;
                errors?: Record<string, string[] | string>;
            };

            if (resp.status === 409) {
                toast.error(
                    data.message ??
                        'This form was updated in another session. Reload before saving.',
                );
                return;
            }
            if (!resp.ok) {
                const firstErr = data.errors
                    ? Object.values(data.errors)
                          .flatMap((v) => (Array.isArray(v) ? v : [v]))
                          .find(Boolean)
                    : undefined;
                toast.error(firstErr ?? data.message ?? 'Could not save form blueprint.');
                return;
            }

            if (data.etag) setEtag(data.etag);
            if (typeof data.yaml === 'string') setPreviewYaml(data.yaml);
            if (data.jsonSchema) setPreviewSchema(data.jsonSchema);
            setDirty(false);
            toast.success('Form blueprint saved.');
        } catch {
            toast.error('Network error while saving form.');
        } finally {
            setSaving(false);
        }
    }, [buildPayload, cpPrefix, saving, workspace.canManage, workspace.handle]);

    useSaveScope({
        scopeId: `form-builder:${workspace.handle}`,
        isDirty: dirty,
        isSaving: saving,
        enabled: workspace.canManage,
        onSave: handleSave,
    });

    const navGuard = useUnsavedChangesGuard(dirty);

    const handleAddTile = (tile: PaletteTileDef) => {
        const existing = new Set(
            items.map((it) =>
                isPresentationFieldEntry(it)
                    ? (it.id ?? '')
                    : isImportFieldEntry(it)
                      ? it.import
                      : it.handle,
            ),
        );
        const created = tile.createEntry(existing);
        setItems((prev) => {
            const next = [...prev, created];
            setSelectedIndex(next.length - 1);
            return next;
        });
        setDirty(true);
    };

    const handleDuplicate = (idx: number) => {
        const src = items[idx];
        if (!src) return;
        const existing = new Set(
            items.map((it) =>
                isPresentationFieldEntry(it)
                    ? (it.id ?? '')
                    : isImportFieldEntry(it)
                      ? it.import
                      : it.handle,
            ),
        );
        let cloned: BuilderCanvasItem;
        if (isImportFieldEntry(src)) {
            cloned = { ...src };
        } else if (isPresentationFieldEntry(src)) {
            let nextId = `${src.id ?? src.presentation}_copy`;
            let n = 2;
            while (existing.has(nextId)) {
                nextId = `${src.id ?? src.presentation}_copy_${n++}`;
            }
            cloned = { ...src, id: nextId };
        } else {
            let nextHandle = `${src.handle}_copy`;
            let n = 2;
            while (existing.has(nextHandle)) {
                nextHandle = `${src.handle}_copy_${n++}`;
            }
            cloned = {
                ...src,
                handle: nextHandle,
                display: `${src.display} (Copy)`,
                config: src.config ? { ...src.config } : {},
            };
        }
        setItems((prev) => {
            const next = [...prev];
            next.splice(idx + 1, 0, cloned);
            return next;
        });
        setSelectedIndex(idx + 1);
        setDirty(true);
    };

    const handleDelete = (idx: number) => {
        setItems((prev) => prev.filter((_, i) => i !== idx));
        setSelectedIndex((prev) => {
            if (prev === null) return null;
            if (prev === idx) return items.length > 1 ? Math.max(0, idx - 1) : null;
            return prev > idx ? prev - 1 : prev;
        });
        setDirty(true);
    };

    const handleReorder = (from: number, to: number) => {
        setItems((prev) => arrayMove(prev, from, to));
        setSelectedIndex(to);
        setDirty(true);
    };

    const handleInspectorChange = (updated: BuilderInspectorItem) => {
        if (selectedIndex === null) return;
        setItems((prev) => prev.map((it, idx) => (idx === selectedIndex ? updated : it)));
        setDirty(true);
    };

    const openPreviewDrawer = async () => {
        setPreviewOpen(true);
        setPreviewLoading(true);
        try {
            const resp = await cpFetch(`${cpPrefix}/forms/${workspace.handle}/blueprint/preview`, {
                method: 'POST',
                headers: buildJsonHeaders(),
                body: JSON.stringify(buildPayload()),
            });
            const data = (await resp.json().catch(() => ({}))) as {
                valid?: boolean;
                yaml?: string;
                jsonSchema?: Record<string, unknown>;
                errors?: Array<{ path: string; message: string }>;
            };
            if (data.valid) {
                setPreviewYaml(data.yaml ?? '');
                setPreviewSchema(data.jsonSchema ?? {});
            } else if (data.errors && data.errors.length > 0) {
                setPreviewYaml(
                    `# Validation errors:\n${data.errors.map((e) => `# - ${e.path}: ${e.message}`).join('\n')}`,
                );
            }
        } catch {
            // Keep existing cached preview.
        } finally {
            setPreviewLoading(false);
        }
    };

    const selectedItem =
        selectedIndex !== null && selectedIndex >= 0 && selectedIndex < items.length
            ? items[selectedIndex]
            : null;

    return (
        <StudioLayout
            activeSection="forms"
            collapseRail
            noMainScroll
            customTopBar={(helpers) => (
                <FormWorkspaceHeader
                    workspace={workspace}
                    activeTab="builder"
                    helpers={helpers}
                    onSave={() => void handleSave()}
                    saving={saving}
                    dirty={dirty}
                />
            )}
        >
            <Head title={`${workspace.title} · Builder`} />

            <div className="flex h-full min-h-0 flex-1 overflow-hidden">
                <FormPalette onAddTile={handleAddTile} disabled={!workspace.canManage} />
                <FormPreviewCanvas
                    items={items}
                    selectedIndex={selectedIndex}
                    onSelect={setSelectedIndex}
                    onDuplicate={handleDuplicate}
                    onDelete={handleDelete}
                    onReorder={handleReorder}
                    readOnly={!workspace.canManage}
                />
                <FormFieldInspector
                    item={selectedItem}
                    allFields={allInlineFields}
                    onChange={handleInspectorChange}
                    onClose={() => setSelectedIndex(null)}
                    onOpenPreviewDrawer={() => void openPreviewDrawer()}
                    readOnly={!workspace.canManage}
                />
            </div>

            <Dialog open={previewOpen} onOpenChange={setPreviewOpen}>
                <DialogContent className="max-w-2xl">
                    <DialogHeader>
                        <DialogTitle>Blueprint YAML &amp; JSON Schema</DialogTitle>
                        <DialogDescription>
                            Compiled live from your current Form Builder canvas without saving to
                            disk.
                        </DialogDescription>
                    </DialogHeader>
                    <div className="flex items-center gap-1 rounded-md border border-border bg-subtle p-0.5 w-fit">
                        {(
                            [
                                { key: 'yaml', label: `blueprints/forms/${workspace.handle}.yaml` },
                                { key: 'schema', label: 'Draft 2020-12 JSON Schema' },
                            ] as const
                        ).map((t) => (
                            <button
                                key={t.key}
                                type="button"
                                onClick={() => setPreviewTab(t.key)}
                                className={cn(
                                    'rounded px-2.5 py-1 font-mono text-xs font-medium',
                                    previewTab === t.key
                                        ? 'bg-surface text-ink shadow-xs'
                                        : 'text-ink-muted hover:text-ink',
                                )}
                            >
                                {t.label}
                            </button>
                        ))}
                    </div>
                    <pre className="max-h-[420px] overflow-auto rounded-lg border border-border bg-subtle p-3.5 font-mono text-[12px] leading-relaxed text-ink">
                        {previewLoading
                            ? 'Compiling preview…'
                            : previewTab === 'yaml'
                              ? previewYaml
                              : JSON.stringify(previewSchema, null, 2)}
                    </pre>
                </DialogContent>
            </Dialog>

            <UnsavedChangesDialog
                open={Boolean(navGuard.pendingNavUrl)}
                onCancel={navGuard.cancelLeave}
                onConfirmLeave={navGuard.confirmLeave}
            />
        </StudioLayout>
    );
}
