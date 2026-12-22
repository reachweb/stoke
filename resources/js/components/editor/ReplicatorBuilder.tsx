import * as React from 'react';
import { createPortal } from 'react-dom';
import {
    closestCenter,
    DndContext,
    DragOverlay,
    KeyboardSensor,
    PointerSensor,
    useSensor,
    useSensors,
    type DragEndEvent,
    type DragStartEvent,
} from '@dnd-kit/core';
import {
    arrayMove,
    SortableContext,
    sortableKeyboardCoordinates,
    useSortable,
    verticalListSortingStrategy,
} from '@dnd-kit/sortable';
import { CSS } from '@dnd-kit/utilities';
import {
    AlertCircle,
    ArrowDown,
    ArrowUp,
    ChevronDown,
    ChevronRight,
    ChevronsDownUp,
    ChevronsUpDown,
    Copy,
    GripVertical,
    Layers,
    MoreHorizontal,
    Plus,
    Search,
    Trash2,
} from 'lucide-react';
import { ulid } from 'ulid';
import { hasAnyNestedError } from '@/components/editor/AesopContext';
import {
    buildBlockDefaultValues,
    extractBlockSummary,
    iconForBlock,
} from '@/components/editor/blockIcons';
import { FieldRenderer, gridSpanClassForWidth } from '@/components/fields/FieldRenderer';
import { FieldTypeIcon } from '@/components/fields/FieldTypeIcon';
import type { FieldRenderContext } from '@/components/fields/types';
import { usePreviewLinkContext } from '@/components/studio/PreviewLinkContext';
import {
    useStudioFloatingZIndex,
    useStudioPortalContainer,
} from '@/components/studio/StudioPortalContext';
import { Button } from '@/components/ui/button';
import {
    DropdownMenu,
    DropdownMenuContent,
    DropdownMenuItem,
    DropdownMenuSeparator,
    DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import { Kbd } from '@/components/ui/kbd';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import { Switch } from '@/components/ui/switch';
import { isFieldVisible } from '@/lib/conditions';
import { cn } from '@/lib/utils';
import type { ReplicatorBlockValue, ResolvedBlockDef } from '@/types/blueprint';

const RESERVED_REPLICATOR_KEYS = new Set(['id', 'type', 'enabled']);

function cloneBlock<T>(value: T): T {
    if (typeof structuredClone === 'function') {
        return structuredClone(value);
    }
    return JSON.parse(JSON.stringify(value)) as T;
}

/**
 * Extracts block field values excluding the reserved flattened envelope keys (`id`, `type`, `enabled`).
 */
function extractBlockValues(block: ReplicatorBlockValue): Record<string, unknown> {
    const out: Record<string, unknown> = {};
    for (const [k, v] of Object.entries(block)) {
        if (!RESERVED_REPLICATOR_KEYS.has(k)) {
            out[k] = v;
        }
    }
    return out;
}

/**
 * Constructs a canonical **flattened** `ReplicatorBlockValue` (`{ id, type, enabled, ...values }`)
 * matching Rust `stoke-core::schema::ReplicatorBlock` (`#[serde(flatten)]`, `R4.1 §1.1`).
 */
export function createFlattenedReplicatorBlock(
    schema: ResolvedBlockDef,
    id: string = ulid(),
): ReplicatorBlockValue {
    const defaults = buildBlockDefaultValues(schema.fields);
    const cleaned: Record<string, unknown> = {};
    for (const [k, v] of Object.entries(defaults)) {
        if (!RESERVED_REPLICATOR_KEYS.has(k)) {
            cleaned[k] = v;
        }
    }
    return {
        id,
        type: schema.handle,
        enabled: true,
        ...cleaned,
    };
}

interface AddBlockPopoverProps {
    blocks: readonly ResolvedBlockDef[];
    insertIndex: number;
    insertLabel: string;
    disabled?: boolean;
    alwaysVisible?: boolean;
    onSelect: (schema: ResolvedBlockDef, insertIndex: number) => void;
}

function AddBlockBetweenBar({
    blocks,
    insertIndex,
    insertLabel,
    disabled = false,
    alwaysVisible = false,
    onSelect,
}: AddBlockPopoverProps) {
    const [open, setOpen] = React.useState(false);
    const [query, setQuery] = React.useState('');
    const [activeIdx, setActiveIdx] = React.useState(0);
    const inputRef = React.useRef<HTMLInputElement | null>(null);

    const filtered = React.useMemo(() => {
        const q = query.trim().toLowerCase();
        if (!q) return [...blocks];
        return blocks.filter(
            (b) =>
                b.title.toLowerCase().includes(q) ||
                b.handle.toLowerCase().includes(q) ||
                (b.description ?? '').toLowerCase().includes(q),
        );
    }, [blocks, query]);

    React.useEffect(() => {
        setActiveIdx(0);
    }, [query, open]);

    const handleChoose = (schema: ResolvedBlockDef | undefined) => {
        if (!schema) return;
        onSelect(schema, insertIndex);
        setOpen(false);
        setQuery('');
    };

    if (blocks.length === 0 || disabled) {
        return null;
    }

    return (
        <div
            className={cn(
                'group/addbar relative flex items-center justify-center py-1 transition-opacity',
                alwaysVisible || open ? 'opacity-100' : 'opacity-65 hover:opacity-100 focus-within:opacity-100',
            )}
        >
            <div
                className={cn(
                    'pointer-events-none absolute inset-x-0 top-1/2 -translate-y-1/2 border-t border-dashed transition-colors',
                    open
                        ? 'border-signal-strong'
                        : 'border-border group-hover/addbar:border-border-accent-soft',
                )}
                aria-hidden="true"
            />

            <Popover
                open={open}
                onOpenChange={(next) => {
                    setOpen(next);
                    if (next) {
                        setQuery('');
                        requestAnimationFrame(() => inputRef.current?.focus());
                    }
                }}
            >
                <PopoverTrigger asChild>
                    <button
                        type="button"
                        aria-label={`Add block (${insertLabel.toLowerCase()})`}
                        data-testid={`replicator-add-at-${insertIndex}`}
                        className={cn(
                            'relative inline-flex h-7 items-center gap-1 rounded-full border bg-surface px-3 text-xs font-medium shadow-sm transition-colors cursor-pointer',
                            open
                                ? 'border-border-focus bg-surface text-ink ring-2 ring-border-focus/15'
                                : 'border-border-strong text-ink-secondary hover:border-border-focus hover:bg-subtle hover:text-ink',
                        )}
                    >
                        <Plus className="h-3.5 w-3.5" strokeWidth={2} aria-hidden="true" />
                        <span>Add block</span>
                    </button>
                </PopoverTrigger>

                <PopoverContent
                    align="center"
                    sideOffset={8}
                    className="w-[460px] max-w-[calc(100vw-2rem)] p-0"
                    onKeyDown={(e) => {
                        if (filtered.length === 0) return;
                        if (e.key === 'ArrowDown' || e.key === 'ArrowRight') {
                            e.preventDefault();
                            setActiveIdx((prev) => (prev + 1) % filtered.length);
                        } else if (e.key === 'ArrowUp' || e.key === 'ArrowLeft') {
                            e.preventDefault();
                            setActiveIdx((prev) => (prev - 1 + filtered.length) % filtered.length);
                        } else if (e.key === 'Enter') {
                            e.preventDefault();
                            handleChoose(filtered[activeIdx]);
                        }
                    }}
                >
                    <div className="flex items-center gap-2 border-b border-border px-3 py-2">
                        <Search
                            className="h-3.5 w-3.5 shrink-0 text-ink-muted"
                            strokeWidth={1.75}
                            aria-hidden="true"
                        />
                        <input
                            ref={inputRef}
                            type="text"
                            value={query}
                            onChange={(e) => setQuery(e.target.value)}
                            placeholder="Filter blocks…"
                            aria-label="Filter blocks"
                            className="h-7 flex-1 bg-transparent text-[13px] text-ink placeholder:text-ink-muted focus:outline-none"
                        />
                        <Kbd>Esc</Kbd>
                    </div>

                    <div className="max-h-60 overflow-y-auto p-2">
                        {filtered.length === 0 ? (
                            <div className="py-5 text-center text-xs text-ink-muted">
                                No blocks match &ldquo;{query}&rdquo;.
                            </div>
                        ) : (
                            <div
                                role="listbox"
                                aria-label="Allowed blocks"
                                className="grid grid-cols-1 gap-1 sm:grid-cols-3"
                            >
                                {filtered.map((schema, idx) => {
                                    const Icon = iconForBlock(schema);
                                    const active = idx === activeIdx;
                                    return (
                                        <button
                                            key={schema.handle}
                                            type="button"
                                            role="option"
                                            aria-selected={active}
                                            onMouseEnter={() => setActiveIdx(idx)}
                                            onClick={() => handleChoose(schema)}
                                            className={cn(
                                                'flex items-center gap-2 rounded-md px-2 py-2 text-left text-[13px] transition-colors cursor-pointer',
                                                active
                                                    ? 'bg-subtle text-ink'
                                                    : 'text-ink-secondary hover:bg-subtle/70 hover:text-ink',
                                            )}
                                        >
                                            <span
                                                className={cn(
                                                    'grid h-6 w-6 shrink-0 place-items-center rounded-sm border bg-surface',
                                                    active
                                                        ? 'border-border-accent-soft text-signal-strong'
                                                        : 'border-border text-ink-muted',
                                                )}
                                            >
                                                <Icon
                                                    className="h-3.5 w-3.5"
                                                    strokeWidth={1.75}
                                                    aria-hidden="true"
                                                />
                                            </span>
                                            <span className="min-w-0 truncate font-medium">
                                                {schema.title}
                                            </span>
                                        </button>
                                    );
                                })}
                            </div>
                        )}
                    </div>

                    <div className="flex items-center justify-between border-t border-border bg-canvas/50 px-3 py-1.5 text-[11px] text-ink-muted">
                        <span>{insertLabel}</span>
                        <span className="inline-flex items-center gap-1">
                            <Kbd>↵</Kbd>
                            <span>Insert</span>
                        </span>
                    </div>
                </PopoverContent>
            </Popover>
        </div>
    );
}

interface SortableReplicatorCardProps {
    block: ReplicatorBlockValue;
    index: number;
    total: number;
    fieldId: string;
    fieldPath: string;
    schema?: ResolvedBlockDef;
    collapsed: boolean;
    disabled?: boolean;
    rootData: Record<string, unknown>;
    context?: FieldRenderContext;
    getErrorAtPath?: (path: string) => string | undefined;
    onToggleCollapse: () => void;
    onToggleEnabled: (enabled: boolean) => void;
    onFieldChange: (childHandle: string, nextVal: unknown) => void;
    onDuplicate: () => void;
    onMove: (direction: 'up' | 'down') => void;
    onRemove: () => void;
}

function SortableReplicatorCard({
    block,
    index,
    total,
    fieldId,
    fieldPath,
    schema,
    collapsed,
    disabled,
    rootData,
    context,
    getErrorAtPath,
    onToggleCollapse,
    onToggleEnabled,
    onFieldChange,
    onDuplicate,
    onMove,
    onRemove,
}: SortableReplicatorCardProps) {
    const {
        attributes,
        listeners,
        setNodeRef,
        transform,
        transition,
        isDragging,
    } = useSortable({ id: block.id, disabled });

    const blockTitle = schema?.title ?? block.type;
    const BlockIcon = iconForBlock({
        handle: block.type || 'block',
        icon: schema?.icon ?? null,
    });
    const blockValues = React.useMemo(() => extractBlockValues(block), [block]);
    const summary = React.useMemo(
        () => extractBlockSummary(schema, blockValues),
        [blockValues, schema],
    );

    const blockPathPrefix = `${fieldPath}.${index}`;
    const envelopeError =
        getErrorAtPath?.(`${blockPathPrefix}.type`) ?? getErrorAtPath?.(`${blockPathPrefix}.id`);
    const hasErrors = Boolean(
        envelopeError ||
            (schema && hasAnyNestedError(schema.fields, blockPathPrefix, getErrorAtPath)),
    );

    const style: React.CSSProperties = {
        transform: CSS.Transform.toString(transform),
        transition,
    };

    const { linkedBlockId } = usePreviewLinkContext();
    const isPreviewLinked = Boolean(linkedBlockId && linkedBlockId === block.id);

    return (
        <div
            ref={setNodeRef}
            style={style}
            data-block-id={block.id}
            data-replicator-block={block.type}
            data-replicator-id={block.id}
            data-replicator-index={index}
            data-preview-linked={isPreviewLinked ? 'true' : undefined}
            className={cn(
                'overflow-hidden rounded-lg border bg-surface shadow-sm transition-colors',
                hasErrors ? 'border-danger ring-3 ring-danger/15' : 'border-border',
                isPreviewLinked && 'stoke-linked-block',
                !block.enabled && 'opacity-60',
                isDragging && 'opacity-35 ring-2 ring-signal',
            )}
        >
            {/* Block Card Header (`frame:xlnvbstl6m`) */}
            <div
                className={cn(
                    'flex min-h-[42px] items-center justify-between gap-2 px-3 py-1.5',
                    collapsed ? 'bg-surface' : 'border-b border-border bg-subtle/70',
                    !block.enabled && 'bg-subtle/40',
                )}
            >
                <div className="flex min-w-0 flex-1 items-center gap-2">
                    <button
                        type="button"
                        disabled={disabled}
                        aria-label={`Drag ${blockTitle} block`}
                        title="Drag to reorder block"
                        className="inline-flex h-6 w-5 shrink-0 cursor-grab items-center justify-center rounded-sm text-ink-muted hover:bg-subtle hover:text-ink active:cursor-grabbing disabled:cursor-not-allowed disabled:opacity-40"
                        {...attributes}
                        {...listeners}
                    >
                        <GripVertical className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />
                    </button>

                    <button
                        type="button"
                        onClick={onToggleCollapse}
                        aria-label={collapsed ? `Expand ${blockTitle}` : `Collapse ${blockTitle}`}
                        aria-expanded={!collapsed}
                        className="inline-flex h-6 w-6 shrink-0 items-center justify-center rounded-sm text-ink-muted transition-colors hover:bg-surface hover:text-ink cursor-pointer"
                    >
                        {collapsed ? (
                            <ChevronRight className="h-3.5 w-3.5" aria-hidden="true" />
                        ) : (
                            <ChevronDown className="h-3.5 w-3.5" aria-hidden="true" />
                        )}
                    </button>

                    <span className="inline-flex shrink-0 items-center gap-1.5 rounded-sm border border-border bg-surface px-2 py-0.5 text-xs font-medium text-ink">
                        <BlockIcon
                            className={cn(
                                'h-3.5 w-3.5',
                                !collapsed && block.enabled ? 'text-signal-strong' : 'text-ink-muted',
                            )}
                            strokeWidth={1.75}
                            aria-hidden="true"
                        />
                        <span>{blockTitle}</span>
                    </span>

                    {collapsed && summary && (
                        <span className="min-w-0 truncate text-xs text-ink-muted">{summary}</span>
                    )}

                    {hasErrors && (
                        <span
                            className="inline-flex shrink-0 items-center gap-1 rounded-sm bg-danger-soft px-1.5 py-0.5 text-[11px] font-medium text-danger"
                            aria-label="Block has validation errors"
                        >
                            <AlertCircle className="h-3 w-3" aria-hidden="true" />
                            <span>Fix</span>
                        </span>
                    )}
                </div>

                {/* Right-side actions (`frame:xlnvbstl6m`: Enabled/Disabled switch, Duplicate, More) */}
                <div className="flex shrink-0 items-center gap-2">
                    <label
                        htmlFor={`${fieldId}-blk-${block.id}-enabled`}
                        className={cn(
                            'hidden cursor-pointer text-xs sm:inline',
                            block.enabled ? 'text-ink-secondary' : 'text-ink-muted',
                        )}
                    >
                        {block.enabled ? 'Enabled' : 'Disabled'}
                    </label>
                    <Switch
                        id={`${fieldId}-blk-${block.id}-enabled`}
                        checked={block.enabled}
                        disabled={disabled}
                        aria-label={`${blockTitle} enabled`}
                        onCheckedChange={(checked) => onToggleEnabled(Boolean(checked))}
                    />

                    <button
                        type="button"
                        disabled={disabled}
                        onClick={onDuplicate}
                        aria-label={`Duplicate ${blockTitle}`}
                        title="Duplicate block"
                        className="inline-flex h-7 w-7 items-center justify-center rounded-sm text-ink-muted transition-colors hover:bg-surface hover:text-ink cursor-pointer disabled:opacity-40"
                    >
                        <Copy className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />
                    </button>

                    <DropdownMenu>
                        <DropdownMenuTrigger asChild>
                            <button
                                type="button"
                                disabled={disabled}
                                aria-label={`More actions for ${blockTitle}`}
                                className="inline-flex h-7 w-7 items-center justify-center rounded-sm text-ink-muted transition-colors hover:bg-surface hover:text-ink cursor-pointer disabled:opacity-40"
                            >
                                <MoreHorizontal className="h-3.5 w-3.5" aria-hidden="true" />
                            </button>
                        </DropdownMenuTrigger>
                        <DropdownMenuContent align="end" className="w-44">
                            <DropdownMenuItem
                                disabled={index === 0}
                                onSelect={() => onMove('up')}
                            >
                                <ArrowUp className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />
                                <span>Move up</span>
                            </DropdownMenuItem>
                            <DropdownMenuItem
                                disabled={index >= total - 1}
                                onSelect={() => onMove('down')}
                            >
                                <ArrowDown className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />
                                <span>Move down</span>
                            </DropdownMenuItem>
                            <DropdownMenuItem onSelect={onDuplicate}>
                                <Copy className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />
                                <span>Duplicate</span>
                            </DropdownMenuItem>
                            <DropdownMenuItem onSelect={onToggleCollapse}>
                                {collapsed ? 'Expand block' : 'Collapse block'}
                            </DropdownMenuItem>
                            <DropdownMenuItem onSelect={() => onToggleEnabled(!block.enabled)}>
                                {block.enabled ? 'Disable block' : 'Enable block'}
                            </DropdownMenuItem>
                            <DropdownMenuSeparator />
                            <DropdownMenuItem destructive onSelect={onRemove}>
                                <Trash2 className="h-3.5 w-3.5" aria-hidden="true" />
                                <span>Remove block</span>
                            </DropdownMenuItem>
                        </DropdownMenuContent>
                    </DropdownMenu>
                </div>
            </div>

            {/* Expanded Block Form Body */}
            {!collapsed && (
                <div data-block-body="" className="bg-surface p-4">
                    {envelopeError && (
                        <p
                            role="alert"
                            className="mb-3 flex items-center gap-1.5 text-xs font-medium text-danger"
                        >
                            <AlertCircle className="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
                            <span>{envelopeError}</span>
                        </p>
                    )}

                    {schema ? (
                        <div className="grid grid-cols-12 gap-4">
                            {schema.fields.map((child) => {
                                const visible = isFieldVisible(child, {
                                    root: rootData,
                                    local: blockValues,
                                });
                                if (!visible) return null;

                                const childPath = `${blockPathPrefix}.${child.handle}`;
                                return (
                                    <div
                                        key={child.handle}
                                        className={gridSpanClassForWidth(child.width)}
                                    >
                                        <FieldRenderer
                                            field={child}
                                            name={childPath}
                                            id={`${fieldId}-blk-${block.id}-${child.handle}`}
                                            value={block[child.handle]}
                                            onChange={(nextVal) =>
                                                onFieldChange(child.handle, nextVal)
                                            }
                                            error={getErrorAtPath?.(childPath)}
                                            disabled={disabled}
                                            rootData={rootData}
                                            localData={blockValues}
                                            context={context}
                                            getErrorAtPath={getErrorAtPath}
                                        />
                                    </div>
                                );
                            })}
                        </div>
                    ) : (
                        <div className="rounded-sm border border-dashed border-border-strong bg-subtle/40 px-3 py-2.5 text-xs text-ink-muted">
                            Block schema <code className="font-mono text-ink">{block.type}</code> is
                            not configured on this Replicator field. Existing values are preserved.
                        </div>
                    )}
                </div>
            )}
        </div>
    );
}

export interface ReplicatorBuilderProps {
    id: string;
    name: string;
    label: string;
    handle: string;
    required?: boolean;
    instructions?: string | null;
    value: readonly ReplicatorBlockValue[] | null | undefined;
    onChange: (blocks: ReplicatorBlockValue[]) => void;
    allowedBlocks: readonly ResolvedBlockDef[];
    error?: string;
    disabled?: boolean;
    rootData?: Record<string, unknown>;
    context?: FieldRenderContext;
    getErrorAtPath?: (path: string) => string | undefined;
}

/**
 * Modular Replicator Block Builder (`T4.9`, Paraframe `frame:xlnvbstl6m`):
 * - Uses `@dnd-kit/core` + `@dnd-kit/sortable` + `<DragOverlay>` inside `useStudioPortalContainer()`
 * - Emits canonical **flattened** `ReplicatorBlock` objects (`{ id, type, enabled, ...values }`)
 * - Between-block `+ Add block` searchable popover, collapse/expand individual or all,
 *   duplicate with fresh ULID, enable/disable toggle, auto-expand on validation error,
 *   and `aria-live="polite"` announcements.
 */
export function ReplicatorBuilder({
    id,
    name,
    label,
    handle,
    required = false,
    instructions,
    value,
    onChange,
    allowedBlocks,
    error,
    disabled = false,
    rootData = {},
    context,
    getErrorAtPath,
}: ReplicatorBuilderProps) {
    const portalContainer = useStudioPortalContainer();
    const floatingZIndex = useStudioFloatingZIndex();

    const blocks: ReplicatorBlockValue[] = React.useMemo(
        () =>
            Array.isArray(value)
                ? value
                      .filter(
                          (item): item is ReplicatorBlockValue =>
                              Boolean(item) && typeof item === 'object' && !Array.isArray(item),
                      )
                      .map((item) => ({
                          ...item,
                          id: typeof item.id === 'string' && item.id ? item.id : ulid(),
                          type: typeof item.type === 'string' ? item.type : '',
                          enabled: typeof item.enabled === 'boolean' ? item.enabled : true,
                      }))
                : [],
        [value],
    );

    const blocksByHandle = React.useMemo(
        () => new Map(allowedBlocks.map((b) => [b.handle, b])),
        [allowedBlocks],
    );

    const [collapsedIds, setCollapsedIds] = React.useState<Set<string>>(() => new Set());
    const [activeDragId, setActiveDragId] = React.useState<string | null>(null);
    const [announcement, setAnnouncement] = React.useState('');

    const { registerBlockHost, unregisterBlockHost } = usePreviewLinkContext();
    const latestBlocksRef = React.useRef(blocks);
    latestBlocksRef.current = blocks;
    const latestDisabledRef = React.useRef(disabled);
    latestDisabledRef.current = disabled;
    const latestOnChangeRef = React.useRef(onChange);
    latestOnChangeRef.current = onChange;

    React.useEffect(() => {
        const ownerKey = `replicator:${name}`;
        registerBlockHost(ownerKey, {
            expandBlock: (blockId) => {
                setCollapsedIds((prev) => {
                    if (!prev.has(blockId)) return prev;
                    const next = new Set(prev);
                    next.delete(blockId);
                    return next;
                });
            },
            moveBlock: (blockId, direction) => {
                if (latestDisabledRef.current) return false;
                const current = latestBlocksRef.current;
                const idx = current.findIndex((b) => b.id === blockId);
                if (idx < 0) return false;
                const targetIdx = direction === 'up' ? idx - 1 : idx + 1;
                if (targetIdx < 0 || targetIdx >= current.length) return false;
                latestOnChangeRef.current(arrayMove(current, idx, targetIdx));
                return true;
            },
            hideBlock: (blockId) => {
                if (latestDisabledRef.current) return false;
                const current = latestBlocksRef.current;
                const idx = current.findIndex((b) => b.id === blockId);
                if (idx < 0) return false;
                const next = current.map((blk, i) =>
                    i === idx ? { ...blk, enabled: false } : blk,
                );
                latestOnChangeRef.current(next);
                return true;
            },
        });
        return () => unregisterBlockHost(ownerKey);
    }, [name, registerBlockHost, unregisterBlockHost]);

    // Auto-expand any collapsed block that currently has a client or server validation error.
    React.useEffect(() => {
        if (!getErrorAtPath || blocks.length === 0) return;
        const idsWithErrors: string[] = [];
        blocks.forEach((blk, idx) => {
            if (!collapsedIds.has(blk.id)) return;
            const schema = blocksByHandle.get(blk.type);
            const prefix = `${name}.${idx}`;
            const hasErr = Boolean(
                getErrorAtPath(`${prefix}.type`) ||
                    getErrorAtPath(`${prefix}.id`) ||
                    (schema && hasAnyNestedError(schema.fields, prefix, getErrorAtPath)),
            );
            if (hasErr) {
                idsWithErrors.push(blk.id);
            }
        });
        if (idsWithErrors.length > 0) {
            setCollapsedIds((prev) => {
                const next = new Set(prev);
                for (const errId of idsWithErrors) next.delete(errId);
                return next;
            });
        }
    }, [blocks, blocksByHandle, collapsedIds, getErrorAtPath, name]);

    const sensors = useSensors(
        useSensor(PointerSensor, { activationConstraint: { distance: 6 } }),
        useSensor(KeyboardSensor, { coordinateGetter: sortableKeyboardCoordinates }),
    );

    const announce = React.useCallback((msg: string) => {
        setAnnouncement('');
        requestAnimationFrame(() => setAnnouncement(msg));
    }, []);

    const allCollapsed = blocks.length > 0 && blocks.every((b) => collapsedIds.has(b.id));

    const toggleCollapseAll = () => {
        if (allCollapsed) {
            setCollapsedIds(new Set());
            announce(`Expanded all ${blocks.length} blocks.`);
        } else {
            setCollapsedIds(new Set(blocks.map((b) => b.id)));
            announce(`Collapsed all ${blocks.length} blocks.`);
        }
    };

    const handleInsertBlock = (schema: ResolvedBlockDef, insertIndex: number) => {
        const nextBlock = createFlattenedReplicatorBlock(schema);
        const next = [...blocks];
        next.splice(insertIndex, 0, nextBlock);
        onChange(next);
        setCollapsedIds((prev) => {
            const copy = new Set(prev);
            copy.delete(nextBlock.id);
            return copy;
        });
        announce(`Added ${schema.title} block at position ${insertIndex + 1} of ${next.length}.`);
    };

    const handleDuplicateBlock = (index: number) => {
        const source = blocks[index];
        if (!source) return;
        const copy: ReplicatorBlockValue = {
            ...cloneBlock(source),
            id: ulid(),
        };
        const next = [...blocks];
        next.splice(index + 1, 0, copy);
        onChange(next);
        const title = blocksByHandle.get(source.type)?.title ?? source.type;
        announce(`Duplicated ${title} block to position ${index + 2} of ${next.length}.`);
    };

    const handleRemoveBlock = (index: number) => {
        const target = blocks[index];
        if (!target) return;
        const next = blocks.filter((_, i) => i !== index);
        onChange(next);
        setCollapsedIds((prev) => {
            const copy = new Set(prev);
            copy.delete(target.id);
            return copy;
        });
        const title = blocksByHandle.get(target.type)?.title ?? target.type;
        announce(`Removed ${title} block. ${next.length} blocks remaining.`);
    };

    const handleMoveBlock = (index: number, direction: 'up' | 'down') => {
        const targetIndex = direction === 'up' ? index - 1 : index + 1;
        if (targetIndex < 0 || targetIndex >= blocks.length) return;
        const next = arrayMove(blocks, index, targetIndex);
        onChange(next);
        const moved = blocks[index];
        const title = blocksByHandle.get(moved.type)?.title ?? moved.type;
        announce(`Moved ${title} block to position ${targetIndex + 1} of ${next.length}.`);
    };

    const handleToggleEnabled = (index: number, enabled: boolean) => {
        const target = blocks[index];
        if (!target) return;
        const next = blocks.map((blk, i) => (i === index ? { ...blk, enabled } : blk));
        onChange(next);
        const title = blocksByHandle.get(target.type)?.title ?? target.type;
        announce(`${title} block ${enabled ? 'enabled' : 'disabled'}.`);
    };

    const handleBlockFieldChange = (index: number, childHandle: string, nextVal: unknown) => {
        if (RESERVED_REPLICATOR_KEYS.has(childHandle)) return;
        const next = blocks.map((blk, i) =>
            i === index ? { ...blk, [childHandle]: nextVal } : blk,
        );
        onChange(next);
    };

    const handleDragStart = (event: DragStartEvent) => {
        setActiveDragId(String(event.active.id));
    };

    const handleDragEnd = (event: DragEndEvent) => {
        setActiveDragId(null);
        const { active, over } = event;
        if (!over || active.id === over.id) return;
        const oldIndex = blocks.findIndex((b) => b.id === String(active.id));
        const newIndex = blocks.findIndex((b) => b.id === String(over.id));
        if (oldIndex < 0 || newIndex < 0) return;
        const next = arrayMove(blocks, oldIndex, newIndex);
        onChange(next);
        const moved = blocks[oldIndex];
        const title = blocksByHandle.get(moved.type)?.title ?? moved.type;
        announce(`Moved ${title} block to position ${newIndex + 1} of ${next.length}.`);
    };

    const activeDragBlock = activeDragId
        ? blocks.find((b) => b.id === activeDragId) ?? null
        : null;
    const activeDragSchema = activeDragBlock
        ? blocksByHandle.get(activeDragBlock.type)
        : undefined;

    return (
        <div data-field-path={name} id={id} className="space-y-3">
            {/* Replicator Section Header (`frame:xlnvbstl6m`) */}
            <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="flex min-w-0 items-baseline gap-2">
                    <FieldTypeIcon type="replicator" className="self-center" />
                    <span className="text-[13px] font-semibold text-ink">
                        {label}
                        {required && (
                            <span className="ml-0.5 text-ink" aria-hidden="true">
                                *
                            </span>
                        )}
                    </span>
                    <span className="font-mono text-xs text-ink-muted">{handle}</span>
                    <span className="text-xs text-ink-muted tabular-nums">
                        · {blocks.length} {blocks.length === 1 ? 'block' : 'blocks'}
                    </span>
                </div>

                {blocks.length > 0 && (
                    <Button
                        type="button"
                        variant="ghost"
                        size="sm"
                        onClick={toggleCollapseAll}
                        className="h-7 gap-1.5 px-2 text-xs text-ink-secondary"
                    >
                        {allCollapsed ? (
                            <>
                                <ChevronsUpDown className="h-3.5 w-3.5" aria-hidden="true" />
                                <span>Expand all</span>
                            </>
                        ) : (
                            <>
                                <ChevronsDownUp className="h-3.5 w-3.5" aria-hidden="true" />
                                <span>Collapse all</span>
                            </>
                        )}
                    </Button>
                )}
            </div>

            {instructions && (
                <p className="text-xs leading-relaxed text-ink-muted">{instructions}</p>
            )}

            {/* Empty State (1 Lucide icon + 1 sentence + 1 primary action per Design Guide) */}
            {blocks.length === 0 ? (
                <div
                    className={cn(
                        'flex flex-col items-center justify-center rounded-lg border border-dashed bg-surface px-6 py-10 text-center',
                        error ? 'border-danger ring-3 ring-danger/15' : 'border-border-strong',
                    )}
                >
                    <div className="grid h-10 w-10 place-items-center rounded-md border border-border bg-subtle text-ink-muted">
                        <Layers className="h-5 w-5" strokeWidth={1.75} aria-hidden="true" />
                    </div>
                    <p className="mt-3 text-sm text-ink-secondary">
                        No blocks added yet. Build this section by inserting modular blocks.
                    </p>
                    <div className="mt-4">
                        <AddBlockBetweenBar
                            blocks={allowedBlocks}
                            insertIndex={0}
                            insertLabel="Inserts first block"
                            disabled={disabled}
                            alwaysVisible
                            onSelect={handleInsertBlock}
                        />
                    </div>
                </div>
            ) : (
                <DndContext
                    sensors={sensors}
                    collisionDetection={closestCenter}
                    onDragStart={handleDragStart}
                    onDragEnd={handleDragEnd}
                    onDragCancel={() => setActiveDragId(null)}
                >
                    <SortableContext
                        items={blocks.map((b) => b.id)}
                        strategy={verticalListSortingStrategy}
                    >
                        <div className="space-y-1.5">
                            {blocks.map((block, index) => {
                                const schema = blocksByHandle.get(block.type);
                                const prevTitle = schema?.title ?? block.type;
                                return (
                                    <React.Fragment key={block.id}>
                                        <SortableReplicatorCard
                                            block={block}
                                            index={index}
                                            total={blocks.length}
                                            fieldId={id}
                                            fieldPath={name}
                                            schema={schema}
                                            collapsed={collapsedIds.has(block.id)}
                                            disabled={disabled}
                                            rootData={rootData}
                                            context={context}
                                            getErrorAtPath={getErrorAtPath}
                                            onToggleCollapse={() =>
                                                setCollapsedIds((prev) => {
                                                    const next = new Set(prev);
                                                    if (next.has(block.id)) {
                                                        next.delete(block.id);
                                                    } else {
                                                        next.add(block.id);
                                                    }
                                                    return next;
                                                })
                                            }
                                            onToggleEnabled={(en) =>
                                                handleToggleEnabled(index, en)
                                            }
                                            onFieldChange={(h, v) =>
                                                handleBlockFieldChange(index, h, v)
                                            }
                                            onDuplicate={() => handleDuplicateBlock(index)}
                                            onMove={(dir) => handleMoveBlock(index, dir)}
                                            onRemove={() => handleRemoveBlock(index)}
                                        />

                                        <AddBlockBetweenBar
                                            blocks={allowedBlocks}
                                            insertIndex={index + 1}
                                            insertLabel={`Inserts after ${prevTitle}`}
                                            disabled={disabled}
                                            alwaysVisible={index === blocks.length - 1}
                                            onSelect={handleInsertBlock}
                                        />
                                    </React.Fragment>
                                );
                            })}
                        </div>
                    </SortableContext>

                    {/* DragOverlay portaled into active StudioPortalContainer (`R4.1 §2.2 & §5.2`) */}
                    {portalContainer &&
                        createPortal(
                            <DragOverlay>
                                {activeDragBlock ? (
                                    <div
                                        data-stoke-floating-overlay=""
                                        style={{ zIndex: floatingZIndex }}
                                        className="flex items-center gap-2.5 rounded-lg border-2 border-signal-strong bg-surface px-3.5 py-2.5 text-ink shadow-md"
                                    >
                                        <GripVertical
                                            className="h-4 w-4 text-signal-strong"
                                            strokeWidth={1.75}
                                            aria-hidden="true"
                                        />
                                        <span className="inline-flex items-center gap-1.5 rounded-sm border border-border bg-subtle px-2 py-0.5 text-xs font-medium text-ink">
                                            {activeDragSchema?.title ?? activeDragBlock.type}
                                        </span>
                                        <span className="truncate text-xs text-ink-muted">
                                            {extractBlockSummary(
                                                activeDragSchema,
                                                extractBlockValues(activeDragBlock),
                                            )}
                                        </span>
                                    </div>
                                ) : null}
                            </DragOverlay>,
                            portalContainer,
                        )}
                </DndContext>
            )}

            {error && (
                <p
                    role="alert"
                    className="flex items-start gap-1.5 text-xs font-medium leading-snug text-danger"
                >
                    <AlertCircle
                        className="mt-0.5 h-3.5 w-3.5 shrink-0"
                        strokeWidth={1.75}
                        aria-hidden="true"
                    />
                    <span>{error}</span>
                </p>
            )}

            {/* Screen-reader live announcements for DnD & block mutations */}
            <div role="status" aria-live="polite" aria-atomic="true" className="sr-only">
                {announcement}
            </div>
        </div>
    );
}
