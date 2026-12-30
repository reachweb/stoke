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
    rectSortingStrategy,
    SortableContext,
    sortableKeyboardCoordinates,
    useSortable,
} from '@dnd-kit/sortable';
import { CSS } from '@dnd-kit/utilities';
import { Copy, EyeOff, GripVertical, Layers, Star, Trash2, Upload } from 'lucide-react';
import { cn } from '@/lib/utils';
import {
    isPresentationFieldEntry,
    type FormInlineFieldDto,
    type PresentationFieldEntryDto,
} from '@/types/forms';
import {
    isImportFieldEntry,
    type EditableFieldImportEntry,
} from '@/types/schemaBuilder';

export type BuilderCanvasItem =
    | FormInlineFieldDto
    | PresentationFieldEntryDto
    | EditableFieldImportEntry;

export interface FormPreviewCanvasProps {
    items: BuilderCanvasItem[];
    selectedIndex: number | null;
    onSelect: (index: number) => void;
    onDuplicate: (index: number) => void;
    onDelete: (index: number) => void;
    onReorder: (fromIndex: number, toIndex: number) => void;
    readOnly?: boolean;
}

function itemKey(item: BuilderCanvasItem, index: number): string {
    if (isPresentationFieldEntry(item)) {
        return `pres:${item.id ?? index}:${index}`;
    }
    if (isImportFieldEntry(item)) {
        return `import:${item.import}:${index}`;
    }
    return `field:${item.handle}:${index}`;
}

function colSpanClass(width?: number): string {
    switch (width) {
        case 25:
            return 'col-span-12 sm:col-span-3';
        case 33:
            return 'col-span-12 sm:col-span-4';
        case 50:
            return 'col-span-12 sm:col-span-6';
        case 66:
            return 'col-span-12 sm:col-span-8';
        case 75:
            return 'col-span-12 sm:col-span-9';
        default:
            return 'col-span-12';
    }
}

function parseOptions(config?: Record<string, unknown>): string[] {
    const raw = config?.options;
    if (Array.isArray(raw)) {
        return raw.map((o) =>
            typeof o === 'string'
                ? o
                : typeof o === 'object' && o !== null
                  ? String(
                        (o as Record<string, unknown>).label ??
                            (o as Record<string, unknown>).value ??
                            '',
                    )
                  : String(o),
        );
    }
    if (raw && typeof raw === 'object') {
        return Object.values(raw as Record<string, unknown>).map(String);
    }
    return ['Option 1', 'Option 2'];
}

function PreviewFieldBody({ item }: { item: BuilderCanvasItem }) {
    if (isImportFieldEntry(item)) {
        return (
            <div className="flex items-center gap-2 rounded-md border border-dashed border-border bg-subtle px-3 py-2 text-xs text-ink-secondary">
                <Layers className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />
                <span>Imported fieldset</span>
                <span className="font-mono text-[11px] text-ink">{item.import}</span>
                {item.prefix && (
                    <span className="font-mono text-[11px] text-ink-muted">
                        ({item.prefix}*)
                    </span>
                )}
            </div>
        );
    }

    if (isPresentationFieldEntry(item)) {
        if (item.presentation === 'divider') {
            return <hr className="my-2 border-t border-border" />;
        }
        if (item.presentation === 'spacer') {
            return <div className="h-4" aria-hidden="true" />;
        }
        if (item.presentation === 'heading') {
            return (
                <div className="text-[15px] font-semibold tracking-[-0.01em] text-ink">
                    {item.text || 'Section heading'}
                </div>
            );
        }
        return (
            <p className="text-[13px] leading-relaxed text-ink-secondary">
                {item.text || 'Descriptive helper paragraph'}
            </p>
        );
    }

    const cfg = item.config ?? {};
    const isRequired = Boolean(item.required);
    const placeholder = typeof cfg.placeholder === 'string' ? cfg.placeholder : '';
    const instructions = item.instructions ?? '';

    if (cfg.input_type === 'hidden' || cfg.hidden === true) {
        return (
            <div className="flex items-center gap-2 rounded-md border border-dashed border-border bg-subtle px-3 py-2 text-xs text-ink-muted">
                <EyeOff className="h-3.5 w-3.5" aria-hidden="true" />
                <span>Hidden field</span>
                <span className="font-mono text-[11px]">{item.handle}</span>
            </div>
        );
    }

    if (item.type === 'toggle') {
        const consentText =
            typeof cfg.consent_markdown === 'string' && cfg.consent_markdown.trim().length > 0
                ? cfg.consent_markdown
                : typeof cfg.consent_text === 'string' && cfg.consent_text.trim().length > 0
                  ? cfg.consent_text
                  : item.instructions || 'I agree to the privacy policy.';
        return (
            <div className="space-y-1.5">
                <div className="text-[13px] font-medium text-ink">
                    {item.display || item.handle}
                    {isRequired && <span className="ml-0.5 text-ink-muted">*</span>}
                </div>
                <div className="flex items-start gap-2.5 text-[13px] text-ink-secondary">
                    <span className="mt-0.5 h-4 w-4 shrink-0 rounded-[4px] border border-border-strong bg-surface dark:bg-subtle" />
                    <span className="leading-snug">{consentText}</span>
                </div>
            </div>
        );
    }

    return (
        <div className="space-y-1.5">
            <div className="text-[13px] font-medium text-ink">
                {item.display || item.handle}
                {isRequired && <span className="ml-0.5 text-ink-muted">*</span>}
            </div>

            {item.type === 'textarea' ? (
                <div className="min-h-[82px] rounded-md border border-border bg-surface px-3 py-2 text-[13px] text-ink-muted dark:bg-subtle">
                    {placeholder || 'Write your message…'}
                </div>
            ) : item.type === 'select' && cfg.display === 'radio' ? (
                <div className="space-y-1.5 pt-0.5">
                    {parseOptions(cfg).map((opt) => (
                        <div
                            key={opt}
                            className="flex items-center gap-2 text-[13px] text-ink-secondary"
                        >
                            <span className="h-3.5 w-3.5 rounded-full border border-border-strong bg-surface dark:bg-subtle" />
                            <span>{opt}</span>
                        </div>
                    ))}
                </div>
            ) : item.type === 'select' ? (
                <div className="flex h-9 items-center justify-between rounded-md border border-border bg-surface px-3 text-[13px] text-ink-muted dark:bg-subtle">
                    <span>{placeholder || 'Select an option…'}</span>
                    <span className="text-[10px]">▾</span>
                </div>
            ) : item.type === 'checkboxes' ? (
                <div className="space-y-1.5 pt-0.5">
                    {parseOptions(cfg).map((opt) => (
                        <div
                            key={opt}
                            className="flex items-center gap-2 text-[13px] text-ink-secondary"
                        >
                            <span className="h-3.5 w-3.5 rounded-[3px] border border-border-strong bg-surface dark:bg-subtle" />
                            <span>{opt}</span>
                        </div>
                    ))}
                </div>
            ) : item.type === 'number' && cfg.display === 'rating' ? (
                <div className="flex items-center gap-1.5 pt-0.5 text-ink-muted">
                    {Array.from({ length: Number(cfg.max ?? 5) }).map((_, i) => (
                        <Star key={i} className="h-4 w-4" strokeWidth={1.6} aria-hidden="true" />
                    ))}
                </div>
            ) : item.type === 'number' && cfg.display === 'scale' ? (
                <div className="flex flex-wrap gap-1 pt-0.5">
                    {Array.from({
                        length: Math.min(11, Math.max(2, Number(cfg.max ?? 10) - Number(cfg.min ?? 1) + 1)),
                    }).map((_, i) => (
                        <span
                            key={i}
                            className="grid h-7 w-7 place-items-center rounded border border-border bg-surface text-xs text-ink-secondary dark:bg-subtle"
                        >
                            {Number(cfg.min ?? 1) + i}
                        </span>
                    ))}
                </div>
            ) : item.type === 'file' ? (
                <div className="flex flex-col items-center justify-center rounded-lg border border-dashed border-border-strong bg-subtle/40 px-4 py-5 text-center">
                    <Upload className="h-4 w-4 text-ink-muted" aria-hidden="true" />
                    <div className="mt-1.5 text-[13px] text-ink-secondary">
                        Drop a file here or{' '}
                        <span className="font-medium text-ink underline decoration-signal underline-offset-4">
                            browse
                        </span>
                    </div>
                    <div className="mt-0.5 text-[11.5px] text-ink-muted">
                        {Array.isArray(cfg.allowed_extensions) && cfg.allowed_extensions.length > 0
                            ? `${(cfg.allowed_extensions as string[]).map((e) => e.toUpperCase()).join(', ')} up to ${cfg.max_size_mb ?? 10} MB`
                            : `Up to ${cfg.max_size_mb ?? 10} MB`}
                    </div>
                </div>
            ) : item.type === 'group' ? (
                <div className="rounded-lg border border-dashed border-border bg-subtle/40 p-3 text-xs text-ink-muted">
                    Grouped sub-fields ({Array.isArray(cfg.fields) ? cfg.fields.length : 0})
                </div>
            ) : (
                <div className="flex h-9 items-center rounded-md border border-border bg-surface px-3 text-[13px] text-ink-muted dark:bg-subtle">
                    {typeof cfg.prefix === 'string' && cfg.prefix && (
                        <span className="mr-1.5 font-mono text-ink-secondary">{cfg.prefix}</span>
                    )}
                    <span className="truncate">
                        {placeholder ||
                            (item.type === 'date'
                                ? 'YYYY-MM-DD'
                                : item.type === 'time'
                                  ? 'HH:MM'
                                  : `Enter ${(item.display || item.handle).toLowerCase()}`)}
                    </span>
                </div>
            )}

            {instructions && (
                <p className="text-[11.5px] text-ink-muted">{instructions}</p>
            )}
        </div>
    );
}

function SortablePreviewField({
    id,
    item,
    selected,
    onSelect,
    onDuplicate,
    onDelete,
    readOnly,
}: {
    id: string;
    item: BuilderCanvasItem;
    selected: boolean;
    onSelect: () => void;
    onDuplicate: () => void;
    onDelete: () => void;
    readOnly: boolean;
}) {
    const { attributes, listeners, setNodeRef, transform, transition, isDragging } = useSortable({
        id,
        disabled: readOnly,
    });
    const style: React.CSSProperties = {
        transform: CSS.Transform.toString(transform),
        transition,
    };

    const width = isImportFieldEntry(item) ? 100 : (item.width ?? 100);

    return (
        <div
            ref={setNodeRef}
            style={style}
            onClick={onSelect}
            role="button"
            tabIndex={0}
            onKeyDown={(e) => {
                if (e.key === 'Enter' || e.key === ' ') {
                    e.preventDefault();
                    onSelect();
                }
            }}
            data-selected={selected ? 'true' : 'false'}
            className={cn(
                'group relative rounded-lg border p-3 text-left transition-colors focus-visible:outline-none',
                colSpanClass(width),
                isDragging && 'z-20 opacity-60',
                selected
                    ? 'border-signal bg-surface ring-1 ring-signal/25'
                    : 'border-transparent hover:border-border',
            )}
        >
            {/* Floating toolbar pill when selected (`F4` & `F5`) */}
            {selected && !readOnly && (
                <div
                    className="absolute -top-3.5 right-2.5 z-10 inline-flex items-center gap-0.5 rounded-md border border-border bg-surface px-1 py-0.5 shadow-sm"
                    onClick={(e) => e.stopPropagation()}
                >
                    <button
                        type="button"
                        aria-label="Drag to reorder"
                        className="grid h-6 w-6 cursor-grab place-items-center rounded text-ink-muted hover:bg-subtle hover:text-ink active:cursor-grabbing"
                        {...attributes}
                        {...listeners}
                    >
                        <GripVertical className="h-3.5 w-3.5" aria-hidden="true" />
                    </button>
                    <button
                        type="button"
                        onClick={onDuplicate}
                        aria-label="Duplicate field"
                        className="grid h-6 w-6 place-items-center rounded text-ink-muted hover:bg-subtle hover:text-ink"
                    >
                        <Copy className="h-3.5 w-3.5" aria-hidden="true" />
                    </button>
                    <button
                        type="button"
                        onClick={onDelete}
                        aria-label="Delete field"
                        className="grid h-6 w-6 place-items-center rounded text-ink-muted hover:bg-danger-soft hover:text-danger"
                    >
                        <Trash2 className="h-3.5 w-3.5" aria-hidden="true" />
                    </button>
                </div>
            )}

            <PreviewFieldBody item={item} />
        </div>
    );
}

/**
 * Center live preview canvas matching Paraframe `F4` (light) & `F5` (dark):
 * - Single white/dark surface card (`max-w-[680px]`) on `bg-canvas`
 * - 12-column responsive CSS grid with `@dnd-kit` drag-and-drop sorting
 * - Coral outline + floating action toolbar on selected field
 * - Quiet dashed footer drop prompt
 */
export function FormPreviewCanvas({
    items,
    selectedIndex,
    onSelect,
    onDuplicate,
    onDelete,
    onReorder,
    readOnly = false,
}: FormPreviewCanvasProps) {
    const sensors = useSensors(
        useSensor(PointerSensor, { activationConstraint: { distance: 5 } }),
        useSensor(KeyboardSensor, { coordinateGetter: sortableKeyboardCoordinates }),
    );

    const ids = React.useMemo(() => items.map((it, idx) => itemKey(it, idx)), [items]);

    const handleDragEnd = (event: DragEndEvent) => {
        const { active, over } = event;
        if (!over || active.id === over.id) return;
        const oldIdx = ids.indexOf(String(active.id));
        const newIdx = ids.indexOf(String(over.id));
        if (oldIdx >= 0 && newIdx >= 0 && oldIdx !== newIdx) {
            onReorder(oldIdx, newIdx);
        }
    };

    return (
        <div className="flex-1 overflow-y-auto bg-canvas px-4 py-6 sm:px-8">
            <div className="mx-auto w-full max-w-[680px] rounded-xl border border-border bg-surface p-6 shadow-xs">
                <DndContext
                    sensors={sensors}
                    collisionDetection={closestCenter}
                    onDragEnd={handleDragEnd}
                >
                    <SortableContext items={ids} strategy={rectSortingStrategy}>
                        <div className="grid grid-cols-12 gap-x-3 gap-y-2">
                            {items.map((item, idx) => (
                                <SortablePreviewField
                                    key={ids[idx]}
                                    id={ids[idx]}
                                    item={item}
                                    selected={selectedIndex === idx}
                                    onSelect={() => onSelect(idx)}
                                    onDuplicate={() => onDuplicate(idx)}
                                    onDelete={() => onDelete(idx)}
                                    readOnly={readOnly}
                                />
                            ))}
                        </div>
                    </SortableContext>
                </DndContext>

                <div className="mt-4 rounded-lg border border-dashed border-border bg-subtle/40 px-4 py-3 text-center text-[12.5px] text-ink-muted">
                    + Drop a field here or pick from the palette
                </div>
            </div>
        </div>
    );
}
