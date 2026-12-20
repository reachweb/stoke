import * as React from 'react';
import { NodeViewWrapper, type NodeViewProps } from '@tiptap/react';
import {
    AlertCircle,
    ArrowDown,
    ArrowUp,
    ChevronDown,
    ChevronUp,
    Copy,
    GripVertical,
    MoreHorizontal,
    Trash2,
} from 'lucide-react';
import { ulid } from 'ulid';
import {
    hasAnyNestedError,
    useAesopEditorContext,
} from '@/components/editor/AesopContext';
import { extractBlockSummary, iconForBlock } from '@/components/editor/blockIcons';
import { FieldRenderer, gridSpanClassForWidth } from '@/components/fields/FieldRenderer';
import { usePreviewLinkContext } from '@/components/studio/PreviewLinkContext';
import {
    DropdownMenu,
    DropdownMenuContent,
    DropdownMenuItem,
    DropdownMenuSeparator,
    DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import { Switch } from '@/components/ui/switch';
import type { StokeSetAttrs } from '@/lib/aesopCodec';
import { isFieldVisible } from '@/lib/conditions';
import { cn } from '@/lib/utils';

function cloneValues(values: Record<string, unknown>): Record<string, unknown> {
    if (typeof structuredClone === 'function') {
        return structuredClone(values);
    }
    return JSON.parse(JSON.stringify(values)) as Record<string, unknown>;
}

/**
 * React NodeView for inline `AesopNode::Set` (`stokeSet` atom node, `T4.8`), matching
 * Paraframe `frame:md5jaw9bkw`:
 * - Subtle (`bg-subtle`) header bar with `[data-drag-handle]` grip, block badge
 *   pill, `Inline set` caption (or collapsed preview), Enabled/Disabled switch, overflow menu,
 *   and collapse chevron.
 * - `data-stoke-set-interactive` protects nested `FieldRenderer` controls from ProseMirror events.
 * - Guards `getPos() === undefined` per TipTap v3 contract (`R4.1 §1.2`).
 * - Plumbs nested validation errors at `${fieldPath}.${aesopIndex}.values.${handle}` and
 *   auto-expands collapsed cards when errors appear.
 */
export function AesopSetNodeView({
    node,
    editor,
    getPos,
    updateAttributes,
    deleteNode,
    selected,
}: NodeViewProps) {
    const ctx = useAesopEditorContext();
    const attrs = (node.attrs ?? {}) as Partial<StokeSetAttrs>;
    const setId = typeof attrs.id === 'string' && attrs.id ? attrs.id : 'set';
    const blockType = typeof attrs.blockType === 'string' ? attrs.blockType : '';
    const enabled = typeof attrs.enabled === 'boolean' ? attrs.enabled : true;
    const values: Record<string, unknown> =
        attrs.values && typeof attrs.values === 'object' && !Array.isArray(attrs.values)
            ? (attrs.values as Record<string, unknown>)
            : {};

    const blockSchema = ctx.blocksByHandle.get(blockType);
    const BlockIcon = iconForBlock({
        handle: blockType || 'set',
        icon: blockSchema?.icon ?? null,
    });
    const blockTitle = blockSchema?.title ?? (blockType || 'Inline Set');

    const [collapsed, setCollapsed] = React.useState(false);
    const { linkedBlockId } = usePreviewLinkContext();
    const isPreviewLinked = Boolean(linkedBlockId && linkedBlockId === setId);

    // Auto-expand once per unique Click-to-Edit expand request without blocking manual re-collapse.
    const lastExpandSeqRef = React.useRef(0);
    React.useEffect(() => {
        if (
            ctx.expandRequest &&
            ctx.expandRequest.blockId === setId &&
            ctx.expandRequest.seq !== lastExpandSeqRef.current
        ) {
            lastExpandSeqRef.current = ctx.expandRequest.seq;
            setCollapsed(false);
        }
    }, [ctx.expandRequest, setId]);

    // Resolve live top-level child index (`aesopIndex`) safely with TipTap v3 `getPos()` guard.
    const pos = typeof getPos === 'function' ? getPos() : undefined;
    let aesopIndex: number | null = null;
    if (typeof pos === 'number' && pos >= 0 && pos <= editor.state.doc.content.size) {
        try {
            aesopIndex = editor.state.doc.resolve(pos).index(0);
        } catch {
            aesopIndex = null;
        }
    }

    const baseErrorPrefix =
        aesopIndex !== null ? `${ctx.fieldPath}.${aesopIndex}.values` : null;
    const envelopeError =
        aesopIndex !== null
            ? ctx.getErrorAtPath?.(`${ctx.fieldPath}.${aesopIndex}.type`) ??
              ctx.getErrorAtPath?.(`${ctx.fieldPath}.${aesopIndex}.id`)
            : undefined;
    const hasFieldErrors = Boolean(
        envelopeError ||
            (baseErrorPrefix &&
                blockSchema &&
                hasAnyNestedError(blockSchema.fields, baseErrorPrefix, ctx.getErrorAtPath)),
    );

    // Auto-expand collapsed inline set whenever validation surfaces an error inside it.
    React.useEffect(() => {
        if (hasFieldErrors && collapsed) {
            setCollapsed(false);
        }
    }, [collapsed, hasFieldErrors]);

    const handleFieldChange = React.useCallback(
        (childHandle: string, nextVal: unknown) => {
            if (ctx.disabled) return;
            const safePos = typeof getPos === 'function' ? getPos() : undefined;
            if (typeof safePos !== 'number') return;
            updateAttributes({
                values: {
                    ...values,
                    [childHandle]: nextVal,
                },
            });
        },
        [ctx.disabled, getPos, updateAttributes, values],
    );

    const handleToggleEnabled = React.useCallback(
        (checked: boolean) => {
            if (ctx.disabled) return;
            const safePos = typeof getPos === 'function' ? getPos() : undefined;
            if (typeof safePos !== 'number') return;
            updateAttributes({ enabled: Boolean(checked) });
        },
        [ctx.disabled, getPos, updateAttributes],
    );

    const handleDuplicate = React.useCallback(() => {
        if (ctx.disabled) return;
        const safePos = typeof getPos === 'function' ? getPos() : undefined;
        if (typeof safePos !== 'number') return;
        const insertAt = safePos + node.nodeSize;
        editor
            .chain()
            .insertContentAt(insertAt, {
                type: 'stokeSet',
                attrs: {
                    id: ulid(),
                    blockType,
                    enabled,
                    values: cloneValues(values),
                },
            })
            .run();
    }, [blockType, ctx.disabled, editor, enabled, getPos, node.nodeSize, values]);

    const handleMove = React.useCallback(
        (direction: 'up' | 'down') => {
            if (ctx.disabled) return;
            const safePos = typeof getPos === 'function' ? getPos() : undefined;
            if (typeof safePos !== 'number') return;

            const { doc, tr } = editor.state;
            let idx: number;
            try {
                idx = doc.resolve(safePos).index(0);
            } catch {
                return;
            }

            const targetIdx = direction === 'up' ? idx - 1 : idx + 1;
            if (targetIdx < 0 || targetIdx >= doc.childCount) return;

            const currentNode = doc.child(idx);
            if (direction === 'up') {
                const prevNode = doc.child(targetIdx);
                const prevPos = safePos - prevNode.nodeSize;
                tr.delete(safePos, safePos + currentNode.nodeSize);
                tr.insert(prevPos, currentNode);
            } else {
                const nextNode = doc.child(targetIdx);
                const afterNextPos = safePos + currentNode.nodeSize + nextNode.nodeSize;
                tr.insert(afterNextPos, currentNode);
                tr.delete(safePos, safePos + currentNode.nodeSize);
            }
            editor.view.dispatch(tr);
        },
        [ctx.disabled, editor, getPos],
    );

    const handleDelete = React.useCallback(() => {
        if (ctx.disabled) return;
        const safePos = typeof getPos === 'function' ? getPos() : undefined;
        if (typeof safePos !== 'number') return;
        deleteNode();
    }, [ctx.disabled, deleteNode, getPos]);

    const summary = React.useMemo(
        () => extractBlockSummary(blockSchema, values),
        [blockSchema, values],
    );

    const canMoveUp = aesopIndex !== null && aesopIndex > 0;
    const canMoveDown =
        aesopIndex !== null && aesopIndex < editor.state.doc.childCount - 1;

    return (
        <NodeViewWrapper
            data-block-id={setId}
            data-stoke-set={blockType}
            data-stoke-set-id={setId}
            data-aesop-index={aesopIndex ?? undefined}
            data-preview-linked={isPreviewLinked ? 'true' : undefined}
            className={cn(
                'my-4 overflow-hidden rounded-lg border bg-surface shadow-sm transition-colors select-none',
                hasFieldErrors
                    ? 'border-danger ring-3 ring-danger/15'
                    : isPreviewLinked
                      ? 'border-border stoke-linked-block'
                      : selected
                        ? 'border-signal-strong ring-2 ring-signal/15'
                        : 'border-border',
                !enabled && 'opacity-65',
            )}
        >
            {/* Card Header (`frame:md5jaw9bkw`) */}
            <div
                className={cn(
                    'flex min-h-[40px] items-center justify-between gap-2 bg-subtle px-3 py-1.5',
                    !collapsed && 'border-b border-border',
                )}
            >
                <div className="flex min-w-0 flex-1 items-center gap-2">
                    {/* Explicit drag handle — ONLY element ProseMirror may initiate drags from */}
                    <button
                        type="button"
                        data-drag-handle=""
                        draggable={!ctx.disabled}
                        disabled={ctx.disabled}
                        aria-label={`Drag ${blockTitle} block`}
                        title="Drag to reorder block"
                        className="inline-flex h-6 w-5 shrink-0 cursor-grab items-center justify-center rounded-sm text-ink-muted hover:bg-surface hover:text-ink active:cursor-grabbing disabled:cursor-not-allowed disabled:opacity-40"
                    >
                        <GripVertical className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />
                    </button>

                    <span className="inline-flex shrink-0 items-center gap-1.5 rounded-sm border border-border bg-surface px-2 py-0.5 text-xs font-medium text-ink">
                        <BlockIcon
                            className="h-3.5 w-3.5 text-signal-strong"
                            strokeWidth={1.75}
                            aria-hidden="true"
                        />
                        <span>{blockTitle}</span>
                    </span>

                    {collapsed && summary ? (
                        <span className="truncate text-xs text-ink-muted">{summary}</span>
                    ) : (
                        <span className="hidden truncate text-xs text-ink-muted sm:inline">
                            Inline set
                        </span>
                    )}

                    {hasFieldErrors && (
                        <span
                            className="inline-flex shrink-0 items-center gap-1 rounded-sm bg-danger-soft px-1.5 py-0.5 text-[11px] font-medium text-danger"
                            aria-label="Set has validation errors"
                        >
                            <AlertCircle className="h-3 w-3" aria-hidden="true" />
                            <span>Fix</span>
                        </span>
                    )}
                </div>

                {/* Right-side interactive controls (`data-stoke-set-interactive` stops ProseMirror) */}
                <div
                    data-stoke-set-interactive=""
                    className="flex shrink-0 items-center gap-2"
                >
                    <label
                        htmlFor={`${ctx.fieldId}-set-${setId}-enabled`}
                        className="hidden cursor-pointer text-xs text-ink-secondary sm:inline"
                    >
                        {enabled ? 'Enabled' : 'Disabled'}
                    </label>
                    <Switch
                        id={`${ctx.fieldId}-set-${setId}-enabled`}
                        checked={enabled}
                        disabled={ctx.disabled}
                        aria-label={`${blockTitle} enabled`}
                        onCheckedChange={handleToggleEnabled}
                    />

                    <DropdownMenu>
                        <DropdownMenuTrigger asChild>
                            <button
                                type="button"
                                disabled={ctx.disabled}
                                aria-label={`More actions for ${blockTitle}`}
                                className="inline-flex h-7 w-7 items-center justify-center rounded-sm text-ink-muted transition-colors hover:bg-surface hover:text-ink cursor-pointer disabled:opacity-40"
                            >
                                <MoreHorizontal className="h-3.5 w-3.5" aria-hidden="true" />
                            </button>
                        </DropdownMenuTrigger>
                        <DropdownMenuContent align="end" className="w-44">
                            <DropdownMenuItem
                                disabled={!canMoveUp}
                                onSelect={() => handleMove('up')}
                            >
                                <ArrowUp className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />
                                <span>Move up</span>
                            </DropdownMenuItem>
                            <DropdownMenuItem
                                disabled={!canMoveDown}
                                onSelect={() => handleMove('down')}
                            >
                                <ArrowDown className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />
                                <span>Move down</span>
                            </DropdownMenuItem>
                            <DropdownMenuItem onSelect={handleDuplicate}>
                                <Copy className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />
                                <span>Duplicate set</span>
                            </DropdownMenuItem>
                            <DropdownMenuSeparator />
                            <DropdownMenuItem destructive onSelect={handleDelete}>
                                <Trash2 className="h-3.5 w-3.5" aria-hidden="true" />
                                <span>Remove set</span>
                            </DropdownMenuItem>
                        </DropdownMenuContent>
                    </DropdownMenu>

                    <button
                        type="button"
                        onClick={() => setCollapsed((prev) => !prev)}
                        aria-label={collapsed ? `Expand ${blockTitle}` : `Collapse ${blockTitle}`}
                        aria-expanded={!collapsed}
                        className="inline-flex h-7 w-7 items-center justify-center rounded-sm text-ink-muted transition-colors hover:bg-surface hover:text-ink cursor-pointer"
                    >
                        {collapsed ? (
                            <ChevronDown className="h-3.5 w-3.5" aria-hidden="true" />
                        ) : (
                            <ChevronUp className="h-3.5 w-3.5" aria-hidden="true" />
                        )}
                    </button>
                </div>
            </div>

            {/* Card Body: Nested Blueprint Fields (`data-stoke-set-interactive` stops ProseMirror) */}
            {!collapsed && (
                <div
                    data-stoke-set-interactive=""
                    data-block-body=""
                    className="select-text bg-surface p-4"
                >
                    {envelopeError && (
                        <p
                            role="alert"
                            className="mb-3 flex items-center gap-1.5 text-xs font-medium text-danger"
                        >
                            <AlertCircle className="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
                            <span>{envelopeError}</span>
                        </p>
                    )}

                    {blockSchema ? (
                        <div className="grid grid-cols-12 gap-4">
                            {blockSchema.fields.map((child) => {
                                const visible = isFieldVisible(child, {
                                    root: ctx.rootData,
                                    local: values,
                                });
                                if (!visible) return null;

                                const childPath = baseErrorPrefix
                                    ? `${baseErrorPrefix}.${child.handle}`
                                    : `${ctx.fieldPath}.set.${setId}.values.${child.handle}`;
                                const childError = baseErrorPrefix
                                    ? ctx.getErrorAtPath?.(childPath)
                                    : undefined;

                                return (
                                    <div
                                        key={child.handle}
                                        className={gridSpanClassForWidth(child.width)}
                                    >
                                        <FieldRenderer
                                            field={child}
                                            name={childPath}
                                            id={`${ctx.fieldId}-set-${setId}-${child.handle}`}
                                            value={values[child.handle]}
                                            onChange={(nextVal) =>
                                                handleFieldChange(child.handle, nextVal)
                                            }
                                            error={childError}
                                            disabled={ctx.disabled}
                                            rootData={ctx.rootData}
                                            localData={values}
                                            context={ctx.fieldContext}
                                            getErrorAtPath={ctx.getErrorAtPath}
                                        />
                                    </div>
                                );
                            })}
                        </div>
                    ) : (
                        <div className="rounded-sm border border-dashed border-border-strong bg-subtle/40 px-3 py-2.5 text-xs text-ink-muted">
                            Block schema <code className="font-mono text-ink">{blockType}</code> is
                            not registered on this field. Existing values are preserved safely.
                        </div>
                    )}
                </div>
            )}
        </NodeViewWrapper>
    );
}
