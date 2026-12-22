import * as React from 'react';
import { createPortal } from 'react-dom';
import {
    closestCenter,
    DndContext,
    DragOverlay,
    KeyboardSensor,
    MeasuringStrategy,
    PointerSensor,
    useSensor,
    useSensors,
    type Announcements,
    type DragEndEvent,
    type DragMoveEvent,
    type DragOverEvent,
    type DragStartEvent,
    type KeyboardCoordinateGetter,
} from '@dnd-kit/core';
import {
    SortableContext,
    sortableKeyboardCoordinates,
    useSortable,
    verticalListSortingStrategy,
} from '@dnd-kit/sortable';
import { CSS } from '@dnd-kit/utilities';
import {
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    ArrowUp,
    ChevronDown,
    ChevronRight,
    CornerDownRight,
    GripVertical,
    MoreHorizontal,
    Plus,
    Trash2,
} from 'lucide-react';
import {
    useStudioFloatingZIndex,
    useStudioPortalContainer,
} from '@/components/studio/StudioPortalContext';
import {
    DropdownMenu,
    DropdownMenuContent,
    DropdownMenuItem,
    DropdownMenuSeparator,
    DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import {
    applyTreeDrop,
    countDescendants,
    findTreeNode,
    flattenTree,
    getProjection,
    indentTreeItem,
    moveTreeItemDown,
    moveTreeItemUp,
    outdentTreeItem,
    removeChildrenOf,
    toggleTreeItemCollapsed,
    TREE_INDENT_PX,
    type FlattenedTreeItem,
    type TreeItemNode,
    type TreeProjection,
} from '@/lib/treeDnd';
import { cn } from '@/lib/utils';

export interface ActiveTreeDragInfo<TMeta> {
    activeNode: TreeItemNode<TMeta>;
    overId: string;
    projection: TreeProjection;
    parentLabel: string | null;
}

export interface TreeBuilderRowAction<TMeta> {
    label: string;
    icon?: React.ReactNode;
    destructive?: boolean;
    onSelect: (node: TreeItemNode<TMeta>) => void;
}

export interface TreeBuilderProps<TMeta> {
    items: readonly TreeItemNode<TMeta>[];
    onChange: (nextItems: TreeItemNode<TMeta>[]) => void;
    maxDepth: number;
    ariaLabel: string;
    disabled?: boolean;
    selectedId?: string | null;
    onSelectId?: (id: string) => void;
    /** Optional column header bar rendered directly above tree rows (`ITEM | RESOLVED PATH` or `PAGE | STATUS | URI | EDITED`). */
    columnHeader?: React.ReactNode;
    /** Renders the main visual content of each row (icon, title, badges, columns). */
    renderRowContent: (
        item: FlattenedTreeItem<TMeta>,
        opts: {
            isSelected: boolean;
            isDropTargetParent: boolean;
            descendantCount: number;
        },
    ) => React.ReactNode;
    /** Renders the floating `<DragOverlay>` preview card. */
    renderDragOverlay: (
        activeNode: TreeItemNode<TMeta>,
        projection: TreeProjection | null,
        parentLabel: string | null,
    ) => React.ReactNode;
    /** Optional extra menu actions per row (e.g. "Edit page"). */
    getExtraRowActions?: (item: FlattenedTreeItem<TMeta>) => TreeBuilderRowAction<TMeta>[];
    /** Optional handler for "+ Add child" inside the row overflow menu. */
    onAddChild?: (parentNode: TreeItemNode<TMeta>) => void;
    /** Optional handler for deleting a row from the overflow menu. */
    onDeleteItem?: (node: TreeItemNode<TMeta>) => void;
    /** Called whenever active drag projection changes (for right-side `DRAGGING` preview panel). */
    onDragProjectionChange?: (info: ActiveTreeDragInfo<TMeta> | null) => void;
    /** Empty state rendered when `items` is empty. */
    emptyState?: React.ReactNode;
    className?: string;
}

const MEASURING_CONFIG = {
    droppable: {
        strategy: MeasuringStrategy.Always,
    },
};

/**
 * Custom `@dnd-kit` keyboard coordinate getter supporting `ArrowLeft` / `ArrowRight`
 * indentation steps of ±`TREE_INDENT_PX` during modal Spacebar drag (`R4.1 §4.5`).
 */
const sortableTreeKeyboardCoordinates: KeyboardCoordinateGetter = (event, args) => {
    if (event.code === 'ArrowRight') {
        return {
            x: args.currentCoordinates.x + TREE_INDENT_PX,
            y: args.currentCoordinates.y,
        };
    }
    if (event.code === 'ArrowLeft') {
        return {
            x: args.currentCoordinates.x - TREE_INDENT_PX,
            y: args.currentCoordinates.y,
        };
    }
    return sortableKeyboardCoordinates(event, args);
};

interface SortableTreeRowProps<TMeta> {
    item: FlattenedTreeItem<TMeta>;
    isSelected: boolean;
    isFocused: boolean;
    isDraggingSelf: boolean;
    isDropTargetParent: boolean;
    showDropIndicator: boolean;
    projection: TreeProjection | null;
    projectedParentLabel: string | null;
    maxDepth: number;
    disabled?: boolean;
    renderRowContent: TreeBuilderProps<TMeta>['renderRowContent'];
    extraActions: TreeBuilderRowAction<TMeta>[];
    onFocusRow: () => void;
    onSelectRow: () => void;
    onToggleCollapse: () => void;
    onKeyDownRow: (event: React.KeyboardEvent<HTMLDivElement>) => void;
    onMoveUp: () => void;
    onMoveDown: () => void;
    onIndent: () => void;
    onOutdent: () => void;
    onAddChild?: () => void;
    onDelete?: () => void;
    registerRowRef: (el: HTMLDivElement | null) => void;
}

function SortableTreeRow<TMeta>({
    item,
    isSelected,
    isFocused,
    isDraggingSelf,
    isDropTargetParent,
    showDropIndicator,
    projection,
    projectedParentLabel,
    maxDepth,
    disabled,
    renderRowContent,
    extraActions,
    onFocusRow,
    onSelectRow,
    onToggleCollapse,
    onKeyDownRow,
    onMoveUp,
    onMoveDown,
    onIndent,
    onOutdent,
    onAddChild,
    onDelete,
    registerRowRef,
}: SortableTreeRowProps<TMeta>) {
    const {
        attributes,
        listeners,
        setNodeRef,
        transform,
        transition,
    } = useSortable({ id: item.id, disabled });

    const hasChildren = item.node.children.length > 0;
    const descendantCount = React.useMemo(
        () => (hasChildren ? countDescendants(item.node) : 0),
        [hasChildren, item.node],
    );

    const style: React.CSSProperties = {
        transform: CSS.Translate.toString(transform),
        transition,
    };

    const dropIndentPx = projection ? 16 + projection.depth * TREE_INDENT_PX : 16;

    return (
        <div ref={setNodeRef} style={style} className="relative">
            {isDraggingSelf ? (
                /* Dashed placeholder where the dragged item originated (`frame:x2r5ryqpcs`) */
                <div
                    role="treeitem"
                    aria-level={item.depth + 1}
                    aria-setsize={item.siblingCount}
                    aria-posinset={item.index + 1}
                    aria-selected={isSelected}
                    style={{ marginLeft: 12 + item.depth * TREE_INDENT_PX }}
                    className="my-1 mr-3 flex h-10 items-center justify-between rounded-md border border-dashed border-border-strong bg-subtle/60 px-3 text-xs text-ink-muted"
                >
                    <span className="flex items-center gap-1.5 truncate">
                        <CornerDownRight className="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
                        <span className="truncate">{item.node.label}</span>
                    </span>
                    <span className="shrink-0 text-[11px]">Moving from here</span>
                </div>
            ) : (
                <div
                    ref={registerRowRef}
                    role="treeitem"
                    aria-level={item.depth + 1}
                    aria-setsize={item.siblingCount}
                    aria-posinset={item.index + 1}
                    aria-expanded={hasChildren ? !item.node.collapsed : undefined}
                    aria-selected={isSelected}
                    tabIndex={isFocused ? 0 : -1}
                    data-tree-item-id={item.id}
                    data-tree-depth={item.depth}
                    onFocus={onFocusRow}
                    onClick={onSelectRow}
                    onKeyDown={onKeyDownRow}
                    className={cn(
                        'group/treerow flex min-h-[42px] items-center gap-2 border-b border-border-row pr-3 text-[13.5px] transition-colors last:border-b-0',
                        'focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-border-focus',
                        isDropTargetParent
                            ? 'bg-accent-soft border-border-accent-soft'
                            : isSelected
                              ? 'bg-row-selected shadow-[inset_3px_0_0_0_var(--signal)]'
                              : 'hover:bg-subtle/50',
                    )}
                    style={{ paddingLeft: 12 + item.depth * TREE_INDENT_PX }}
                >
                    {/* Drag Grip Handle */}
                    <button
                        type="button"
                        disabled={disabled}
                        aria-label={`Drag ${item.node.label}`}
                        title="Drag to reorder or nest"
                        onClick={(e) => e.stopPropagation()}
                        className="inline-flex h-6 w-5 shrink-0 cursor-grab items-center justify-center rounded-sm text-ink-muted hover:bg-subtle hover:text-ink active:cursor-grabbing disabled:cursor-not-allowed disabled:opacity-40"
                        {...attributes}
                        {...listeners}
                    >
                        <GripVertical className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />
                    </button>

                    {/* Expand / Collapse Chevron (aligned slot even for leaves) */}
                    {hasChildren ? (
                        <button
                            type="button"
                            disabled={disabled}
                            onClick={(e) => {
                                e.stopPropagation();
                                if (disabled) return;
                                onToggleCollapse();
                            }}
                            aria-label={
                                item.node.collapsed
                                    ? `Expand ${item.node.label}`
                                    : `Collapse ${item.node.label}`
                            }
                            className="inline-flex h-5 w-5 shrink-0 items-center justify-center rounded-sm text-ink-muted transition-colors hover:bg-subtle hover:text-ink cursor-pointer disabled:cursor-not-allowed disabled:opacity-40"
                        >
                            {item.node.collapsed ? (
                                <ChevronRight className="h-3.5 w-3.5" aria-hidden="true" />
                            ) : (
                                <ChevronDown className="h-3.5 w-3.5" aria-hidden="true" />
                            )}
                        </button>
                    ) : (
                        <span className="h-5 w-5 shrink-0" aria-hidden="true" />
                    )}

                    {/* Custom Row Columns / Content */}
                    <div className="flex min-w-0 flex-1 items-center gap-2">
                        {renderRowContent(item, {
                            isSelected,
                            isDropTargetParent,
                            descendantCount,
                        })}
                    </div>

                    {/* Overflow Row Menu (`...`, calling exact same pure keyboard reducers) */}
                    <div onClick={(e) => e.stopPropagation()} className="shrink-0">
                        <DropdownMenu>
                            <DropdownMenuTrigger asChild>
                                <button
                                    type="button"
                                    disabled={disabled}
                                    aria-label={`Actions for ${item.node.label}`}
                                    className="inline-flex h-7 w-7 items-center justify-center rounded-sm text-ink-muted transition-colors hover:bg-subtle hover:text-ink cursor-pointer disabled:opacity-40"
                                >
                                    <MoreHorizontal className="h-4 w-4" aria-hidden="true" />
                                </button>
                            </DropdownMenuTrigger>
                            <DropdownMenuContent align="end" className="w-52">
                                {extraActions.map((act) => (
                                    <DropdownMenuItem
                                        key={act.label}
                                        destructive={act.destructive}
                                        onSelect={() => act.onSelect(item.node)}
                                    >
                                        {act.icon}
                                        <span>{act.label}</span>
                                    </DropdownMenuItem>
                                ))}
                                {extraActions.length > 0 && <DropdownMenuSeparator />}
                                <DropdownMenuItem onSelect={onMoveUp}>
                                    <ArrowUp className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />
                                    <span>Move up</span>
                                </DropdownMenuItem>
                                <DropdownMenuItem onSelect={onMoveDown}>
                                    <ArrowDown className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />
                                    <span>Move down</span>
                                </DropdownMenuItem>
                                <DropdownMenuItem onSelect={onIndent}>
                                    <ArrowRight className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />
                                    <span>Indent under previous</span>
                                </DropdownMenuItem>
                                <DropdownMenuItem
                                    disabled={item.depth === 0}
                                    onSelect={onOutdent}
                                >
                                    <ArrowLeft className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />
                                    <span>Outdent</span>
                                </DropdownMenuItem>
                                {onAddChild && (
                                    <>
                                        <DropdownMenuSeparator />
                                        <DropdownMenuItem
                                            disabled={item.depth + 1 >= maxDepth}
                                            onSelect={onAddChild}
                                        >
                                            <Plus className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />
                                            <span>Add child</span>
                                        </DropdownMenuItem>
                                    </>
                                )}
                                {onDelete && (
                                    <>
                                        <DropdownMenuSeparator />
                                        <DropdownMenuItem destructive onSelect={onDelete}>
                                            <Trash2 className="h-3.5 w-3.5" aria-hidden="true" />
                                            <span>Delete</span>
                                        </DropdownMenuItem>
                                    </>
                                )}
                            </DropdownMenuContent>
                        </DropdownMenu>
                    </div>
                </div>
            )}

            {/* Live Coral Indented Drop Guide Line + Depth Pill (`frame:x2r5ryqpcs`) */}
            {showDropIndicator && projection && (
                <div
                    data-testid="tree-drop-indicator"
                    style={{ left: dropIndentPx }}
                    className="pointer-events-none absolute right-3 -bottom-px z-20 flex items-center"
                >
                    <span
                        className={cn(
                            'h-2 w-2 shrink-0 rounded-full border-2 bg-surface',
                            projection.dropAllowed ? 'border-signal' : 'border-danger',
                        )}
                        aria-hidden="true"
                    />
                    <span
                        className={cn(
                            'ml-1 inline-flex shrink-0 items-center gap-1 rounded-full px-2 py-0.5 text-[11px] font-medium shadow-sm',
                            !projection.dropAllowed
                                ? 'bg-danger-fill text-on-danger'
                                : projection.depthClamped
                                  ? 'border border-warning-border bg-warning-soft text-draft'
                                  : 'bg-signal text-on-signal',
                        )}
                    >
                        <CornerDownRight className="h-3 w-3 shrink-0" aria-hidden="true" />
                        <span>
                            {!projection.dropAllowed
                                ? `Cannot drop · max depth ${maxDepth}`
                                : projection.depthClamped
                                  ? `Max depth ${maxDepth} · Level ${projection.depth + 1}`
                                  : projectedParentLabel
                                    ? `Nest inside "${projectedParentLabel}" · Level ${projection.depth + 1}`
                                    : `Place at root · Level 1`}
                        </span>
                    </span>
                    <span
                        className={cn(
                            'h-0.5 flex-1',
                            projection.dropAllowed ? 'bg-signal' : 'bg-danger-fill',
                        )}
                        aria-hidden="true"
                    />
                </div>
            )}
        </div>
    );
}

/**
 * Unified accessible `@dnd-kit` Hierarchical Tree Builder (`T4.9`, Paraframe `frame:x2r5ryqpcs` &
 * `frame:zg3jqx80rk`):
 * - Uses flattened projection (`treeDnd.ts`), cycle guard (`removeChildrenOf`), subtree-height
 *   `maxDepth` clamping, `minDepth > maxDepth` abort guard, and `MeasuringStrategy.Always`.
 * - Supports full WAI-ARIA `role="tree"` / `role="treeitem"` `Alt+Arrow` keyboard shortcuts,
 *   overflow menus, and `aria-live` announcements.
 */
export function TreeBuilder<TMeta>({
    items,
    onChange,
    maxDepth,
    ariaLabel,
    disabled = false,
    selectedId = null,
    onSelectId,
    columnHeader,
    renderRowContent,
    renderDragOverlay,
    getExtraRowActions,
    onAddChild,
    onDeleteItem,
    onDragProjectionChange,
    emptyState,
    className,
}: TreeBuilderProps<TMeta>) {
    const portalContainer = useStudioPortalContainer();
    const floatingZIndex = useStudioFloatingZIndex();

    const [activeId, setActiveId] = React.useState<string | null>(null);
    const [overId, setOverId] = React.useState<string | null>(null);
    const [projected, setProjected] = React.useState<TreeProjection | null>(null);
    const [focusedId, setFocusedId] = React.useState<string | null>(null);
    const [announcement, setAnnouncement] = React.useState('');

    const rowRefs = React.useRef<Map<string, HTMLDivElement>>(new Map());
    const projectedRef = React.useRef<{
        overId: string;
        depth: number;
        parentId: string | null;
        depthClamped: boolean;
        dropAllowed: boolean;
    } | null>(null);
    const offsetLeftRef = React.useRef(0);

    const visibleFlattened = React.useMemo(() => {
        const flat = flattenTree(items);
        if (!activeId) return flat;
        // Cycle guard (`R4.1 §4.4`): hide active item's descendants during drag so it can never nest inside itself.
        return removeChildrenOf(flat, [activeId]);
    }, [activeId, items]);

    const sortedIds = React.useMemo(
        () => visibleFlattened.map((i) => i.id),
        [visibleFlattened],
    );

    const activeFocusId =
        focusedId && visibleFlattened.some((i) => i.id === focusedId)
            ? focusedId
            : selectedId && visibleFlattened.some((i) => i.id === selectedId)
              ? selectedId
              : visibleFlattened[0]?.id ?? null;

    const announce = React.useCallback((msg: string) => {
        if (!msg) return;
        setAnnouncement('');
        requestAnimationFrame(() => setAnnouncement(msg));
    }, []);

    const focusRowById = React.useCallback((id: string) => {
        setFocusedId(id);
        requestAnimationFrame(() => {
            rowRefs.current.get(id)?.focus();
        });
    }, []);

    const sensors = useSensors(
        useSensor(PointerSensor, { activationConstraint: { distance: 6 } }),
        useSensor(KeyboardSensor, { coordinateGetter: sortableTreeKeyboardCoordinates }),
    );

    const activeNode = React.useMemo(
        () => (activeId ? findTreeNode(items, activeId) : null),
        [activeId, items],
    );

    const projectedParentLabel = React.useMemo(() => {
        if (!projected?.parentId) return null;
        return findTreeNode(items, projected.parentId)?.label ?? null;
    }, [items, projected?.parentId]);

    const updateProjectionIfChanged = React.useCallback(
        (curActiveId: string, curOverId: string, deltaX: number) => {
            const nextProj = getProjection(
                visibleFlattened,
                curActiveId,
                curOverId,
                deltaX,
                TREE_INDENT_PX,
                maxDepth,
            );
            const prev = projectedRef.current;
            if (
                prev &&
                prev.overId === curOverId &&
                prev.depth === nextProj.depth &&
                prev.parentId === nextProj.parentId &&
                prev.depthClamped === nextProj.depthClamped &&
                prev.dropAllowed === nextProj.dropAllowed
            ) {
                return;
            }
            projectedRef.current = {
                overId: curOverId,
                depth: nextProj.depth,
                parentId: nextProj.parentId,
                depthClamped: nextProj.depthClamped,
                dropAllowed: nextProj.dropAllowed,
            };
            setOverId(curOverId);
            setProjected(nextProj);
            const node = findTreeNode(items, curActiveId);
            if (node && onDragProjectionChange) {
                const parentLbl = nextProj.parentId
                    ? findTreeNode(items, nextProj.parentId)?.label ?? null
                    : null;
                onDragProjectionChange({
                    activeNode: node,
                    overId: curOverId,
                    projection: nextProj,
                    parentLabel: parentLbl,
                });
            }
        },
        [items, maxDepth, onDragProjectionChange, visibleFlattened],
    );

    const resetDragState = React.useCallback(() => {
        setActiveId(null);
        setOverId(null);
        setProjected(null);
        projectedRef.current = null;
        offsetLeftRef.current = 0;
        onDragProjectionChange?.(null);
    }, [onDragProjectionChange]);

    const handleDragStart = (event: DragStartEvent) => {
        const id = String(event.active.id);
        setActiveId(id);
        setOverId(id);
        offsetLeftRef.current = 0;
        projectedRef.current = null;
        const flat = removeChildrenOf(flattenTree(items), [id]);
        const initialProj = getProjection(flat, id, id, 0, TREE_INDENT_PX, maxDepth);
        setProjected(initialProj);
        const node = findTreeNode(items, id);
        if (node && onDragProjectionChange) {
            const parentLbl = initialProj.parentId
                ? findTreeNode(items, initialProj.parentId)?.label ?? null
                : null;
            onDragProjectionChange({
                activeNode: node,
                overId: id,
                projection: initialProj,
                parentLabel: parentLbl,
            });
        }
    };

    const handleDragMove = (event: DragMoveEvent) => {
        offsetLeftRef.current = event.delta.x;
        const curActive = String(event.active.id);
        const curOver = event.over ? String(event.over.id) : overId;
        if (curOver) {
            updateProjectionIfChanged(curActive, curOver, event.delta.x);
        }
    };

    const handleDragOver = (event: DragOverEvent) => {
        if (!event.over) return;
        updateProjectionIfChanged(
            String(event.active.id),
            String(event.over.id),
            offsetLeftRef.current,
        );
    };

    const handleDragEnd = (event: DragEndEvent) => {
        const curActive = String(event.active.id);
        const curOver = event.over ? String(event.over.id) : overId;
        const finalProj =
            curOver
                ? getProjection(
                      visibleFlattened,
                      curActive,
                      curOver,
                      offsetLeftRef.current,
                      TREE_INDENT_PX,
                      maxDepth,
                  )
                : null;
        const movedNode = findTreeNode(items, curActive);

        resetDragState();

        if (disabled || !curOver || !finalProj) return;
        if (!finalProj.dropAllowed) {
            announce(
                `Cannot move ${movedNode?.label ?? curActive}: maximum depth of ${maxDepth} reached.`,
            );
            return;
        }

        const nextTree = applyTreeDrop(items, curActive, curOver, finalProj);
        onChange(nextTree);

        if (movedNode) {
            const parentLbl = finalProj.parentId
                ? findTreeNode(items, finalProj.parentId)?.label
                : null;
            announce(
                parentLbl
                    ? `Nested ${movedNode.label} inside ${parentLbl} at level ${finalProj.depth + 1}.`
                    : `Moved ${movedNode.label} to root level.`,
            );
        }
    };

    const dndAnnouncements: Announcements = React.useMemo(
        () => ({
            onDragStart({ active }) {
                const label = findTreeNode(items, String(active.id))?.label ?? String(active.id);
                return `Picked up ${label}. Use arrow keys to reorder and left or right arrow to change nesting level.`;
            },
            onDragOver({ active, over }) {
                if (!over) return undefined;
                const label = findTreeNode(items, String(active.id))?.label ?? String(active.id);
                const overLabel = findTreeNode(items, String(over.id))?.label ?? String(over.id);
                return `${label} is over ${overLabel}.`;
            },
            onDragEnd({ active, over }) {
                const label = findTreeNode(items, String(active.id))?.label ?? String(active.id);
                if (!over) return `${label} was dropped.`;
                return `Dropped ${label}.`;
            },
            onDragCancel({ active }) {
                const label = findTreeNode(items, String(active.id))?.label ?? String(active.id);
                return `Cancelled moving ${label}.`;
            },
        }),
        [items],
    );

    const runMutation = React.useCallback(
        (result: { tree: TreeItemNode<TMeta>[]; moved: boolean; announcement: string }, targetId: string) => {
            if (disabled) return;
            if (result.moved) {
                onChange(result.tree);
                focusRowById(targetId);
            }
            announce(result.announcement);
        },
        [announce, disabled, focusRowById, onChange],
    );

    const handleRowKeyDown = (
        event: React.KeyboardEvent<HTMLDivElement>,
        item: FlattenedTreeItem<TMeta>,
        flatIndex: number,
    ) => {
        if (event.altKey) {
            if (disabled) return;
            if (event.key === 'ArrowUp') {
                event.preventDefault();
                runMutation(moveTreeItemUp(items, item.id), item.id);
            } else if (event.key === 'ArrowDown') {
                event.preventDefault();
                runMutation(moveTreeItemDown(items, item.id), item.id);
            } else if (event.key === 'ArrowRight') {
                event.preventDefault();
                runMutation(indentTreeItem(items, item.id, maxDepth), item.id);
            } else if (event.key === 'ArrowLeft') {
                event.preventDefault();
                runMutation(outdentTreeItem(items, item.id), item.id);
            }
            return;
        }

        if (event.key === 'ArrowDown') {
            event.preventDefault();
            const next = visibleFlattened[flatIndex + 1];
            if (next) focusRowById(next.id);
        } else if (event.key === 'ArrowUp') {
            event.preventDefault();
            const prev = visibleFlattened[flatIndex - 1];
            if (prev) focusRowById(prev.id);
        } else if (event.key === 'ArrowRight') {
            event.preventDefault();
            if (item.node.children.length > 0 && item.node.collapsed) {
                if (!disabled) {
                    onChange(toggleTreeItemCollapsed(items, item.id, false));
                    announce(`${item.node.label} expanded, ${item.node.children.length} items.`);
                }
            } else if (item.node.children.length > 0) {
                focusRowById(item.node.children[0].id);
            }
        } else if (event.key === 'ArrowLeft') {
            event.preventDefault();
            if (item.node.children.length > 0 && !item.node.collapsed) {
                if (!disabled) {
                    onChange(toggleTreeItemCollapsed(items, item.id, true));
                    announce(`${item.node.label} collapsed.`);
                } else if (item.parentId) {
                    focusRowById(item.parentId);
                }
            } else if (item.parentId) {
                focusRowById(item.parentId);
            }
        } else if (event.key === 'Home') {
            event.preventDefault();
            if (visibleFlattened[0]) focusRowById(visibleFlattened[0].id);
        } else if (event.key === 'End') {
            event.preventDefault();
            const last = visibleFlattened[visibleFlattened.length - 1];
            if (last) focusRowById(last.id);
        } else if (event.key === 'Enter') {
            onSelectId?.(item.id);
        }
    };

    if (items.length === 0 && emptyState) {
        return <div className={className}>{emptyState}</div>;
    }

    return (
        <div className={cn('relative', className)}>
            {columnHeader}

            <DndContext
                sensors={sensors}
                collisionDetection={closestCenter}
                measuring={MEASURING_CONFIG}
                accessibility={{ announcements: dndAnnouncements }}
                onDragStart={handleDragStart}
                onDragMove={handleDragMove}
                onDragOver={handleDragOver}
                onDragEnd={handleDragEnd}
                onDragCancel={resetDragState}
            >
                <SortableContext items={sortedIds} strategy={verticalListSortingStrategy}>
                    <div role="tree" aria-label={ariaLabel} className="divide-y divide-border-row">
                        {visibleFlattened.map((item, flatIndex) => {
                            const isDraggingSelf = activeId === item.id;
                            const isDropTargetParent =
                                Boolean(activeId) &&
                                Boolean(projected?.dropAllowed) &&
                                projected?.parentId === item.id;
                            const showDropIndicator =
                                Boolean(activeId) &&
                                overId === item.id &&
                                activeId !== item.id;

                            return (
                                <SortableTreeRow
                                    key={item.id}
                                    item={item}
                                    isSelected={selectedId === item.id}
                                    isFocused={activeFocusId === item.id}
                                    isDraggingSelf={isDraggingSelf}
                                    isDropTargetParent={isDropTargetParent}
                                    showDropIndicator={showDropIndicator}
                                    projection={projected}
                                    projectedParentLabel={projectedParentLabel}
                                    maxDepth={maxDepth}
                                    disabled={disabled}
                                    renderRowContent={renderRowContent}
                                    extraActions={getExtraRowActions?.(item) ?? []}
                                    onFocusRow={() => setFocusedId(item.id)}
                                    onSelectRow={() => {
                                        setFocusedId(item.id);
                                        onSelectId?.(item.id);
                                    }}
                                    onToggleCollapse={() => {
                                        if (disabled) return;
                                        const nextCollapsed = !item.node.collapsed;
                                        onChange(toggleTreeItemCollapsed(items, item.id, nextCollapsed));
                                        announce(
                                            nextCollapsed
                                                ? `${item.node.label} collapsed.`
                                                : `${item.node.label} expanded, ${item.node.children.length} items.`,
                                        );
                                    }}
                                    onKeyDownRow={(e) => handleRowKeyDown(e, item, flatIndex)}
                                    onMoveUp={() => runMutation(moveTreeItemUp(items, item.id), item.id)}
                                    onMoveDown={() => runMutation(moveTreeItemDown(items, item.id), item.id)}
                                    onIndent={() =>
                                        runMutation(indentTreeItem(items, item.id, maxDepth), item.id)
                                    }
                                    onOutdent={() =>
                                        runMutation(outdentTreeItem(items, item.id), item.id)
                                    }
                                    onAddChild={
                                        onAddChild ? () => onAddChild(item.node) : undefined
                                    }
                                    onDelete={
                                        onDeleteItem ? () => onDeleteItem(item.node) : undefined
                                    }
                                    registerRowRef={(el) => {
                                        if (el) {
                                            rowRefs.current.set(item.id, el);
                                        } else {
                                            rowRefs.current.delete(item.id);
                                        }
                                    }}
                                />
                            );
                        })}
                    </div>
                </SortableContext>

                {portalContainer &&
                    createPortal(
                        <DragOverlay dropAnimation={null}>
                            {activeNode ? (
                                <div
                                    data-stoke-floating-overlay=""
                                    style={{ zIndex: floatingZIndex }}
                                    className="pointer-events-none"
                                >
                                    {renderDragOverlay(activeNode, projected, projectedParentLabel)}
                                </div>
                            ) : null}
                        </DragOverlay>,
                        portalContainer,
                    )}
            </DndContext>

            {/* Supplemental WAI-ARIA polite live region (`R4.1 §4.5`) */}
            <div
                role="status"
                aria-live="polite"
                aria-atomic="true"
                data-testid="tree-live-region"
                className="sr-only"
            >
                {announcement}
            </div>
        </div>
    );
}
