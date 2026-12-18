/**
 * Pure flattened-tree DnD projection engine, cycle prevention, subtree-height max-depth
 * clamping, and WAI-ARIA `role="tree"` keyboard reducers (`R4.1 §4.4–4.5`, `T4.9`).
 *
 * Powers both Navigation Trees (`content/trees/navigations/*.yaml`) and Structured
 * Collection Page Trees (`content/trees/collections/*.yaml`) with 100% pure-function
 * Vitest coverage.
 */

import { arrayMove } from '@dnd-kit/sortable';

export const TREE_INDENT_PX = 28;
/** Matches `crates/stoke-core/src/models/tree.rs::MAX_TREE_DEPTH` (`0..=31`). */
export const DEFAULT_COLLECTION_MAX_DEPTH = 32;
/** Matches `crates/stoke-mcp/src/tools/authoring.rs::MAX_NAV_DEPTH`. */
export const DEFAULT_NAV_MAX_DEPTH = 64;

export interface TreeItemNode<TMeta = unknown> {
    /** Stable unique UI ID (`entryId` for CollectionTree; `id` for NavTree). */
    id: string;
    label: string;
    meta: TMeta;
    collapsed?: boolean;
    children: TreeItemNode<TMeta>[];
}

export interface FlattenedTreeItem<TMeta = unknown> {
    id: string;
    parentId: string | null;
    /** Zero-based depth (`0` for root items). */
    depth: number;
    index: number;
    siblingCount: number;
    node: TreeItemNode<TMeta>;
}

export interface TreeProjection {
    depth: number;
    minDepth: number;
    maxDepth: number;
    parentId: string | null;
    /** True when the user dragged further right than `maxDepth` allows (drives visual warning pill). */
    depthClamped: boolean;
    /** False when `minDepth > maxDepth` (e.g., dropping a tall subtree between a parent and child near `treeMaxDepth`); `onDragEnd` MUST abort the move. */
    dropAllowed: boolean;
}

export interface TreeMutationResult<TMeta = unknown> {
    tree: TreeItemNode<TMeta>[];
    moved: boolean;
    announcement: string;
}

/**
 * Computes maximum edge depth inside `node`'s own subtree (`0` for a leaf, `1` for a parent
 * with leaf children, etc.).
 */
export function getSubtreeHeight<T>(node: Pick<TreeItemNode<T>, 'children'>): number {
    if (!node.children || node.children.length === 0) {
        return 0;
    }
    let maxChild = 0;
    for (const child of node.children) {
        const h = 1 + getSubtreeHeight(child);
        if (h > maxChild) maxChild = h;
    }
    return maxChild;
}

/**
 * Counts total descendants under `node` (used for collapsed count badges like `Docs [12]` in
 * Paraframe `frame:zg3jqx80rk`).
 */
export function countDescendants<T>(node: Pick<TreeItemNode<T>, 'children'>): number {
    let total = 0;
    for (const child of node.children) {
        total += 1 + countDescendants(child);
    }
    return total;
}

/**
 * Deterministic DFS pre-order flattening of visible tree rows.
 * Skips descending into `node.collapsed === true` subtrees so collapsed branches move
 * atomically with their parent.
 */
export function flattenTree<T>(
    items: readonly TreeItemNode<T>[],
    parentId: string | null = null,
    depth = 0,
): FlattenedTreeItem<T>[] {
    const out: FlattenedTreeItem<T>[] = [];
    const siblingCount = items.length;

    items.forEach((node, index) => {
        out.push({
            id: node.id,
            parentId,
            depth,
            index,
            siblingCount,
            node,
        });
        if (!node.collapsed && node.children.length > 0) {
            out.push(...flattenTree(node.children, node.id, depth + 1));
        }
    });

    return out;
}

/**
 * Strips all descendants of `excludedParentIds` from a flattened list.
 * Guarantee: when called with `[activeId]` during drag, it is structurally impossible to
 * project a node inside itself or any of its descendants (`TreeCycle` prevented by construction!).
 */
export function removeChildrenOf<T>(
    items: readonly FlattenedTreeItem<T>[],
    excludedParentIds: readonly string[],
): FlattenedTreeItem<T>[] {
    const excluded = new Set<string>(excludedParentIds);
    const out: FlattenedTreeItem<T>[] = [];

    for (const item of items) {
        if (item.parentId !== null && excluded.has(item.parentId)) {
            if (item.node.children.length > 0) {
                excluded.add(item.id);
            }
            continue;
        }
        out.push(item);
    }

    return out;
}

/**
 * Computes the legal target `{ depth, parentId, depthClamped, dropAllowed }` for a drag
 * gesture, enforcing BOTH structural tree continuity AND subtree-height `maxDepth` bounds
 * (`D + subtreeHeight <= treeMaxDepth - 1`) plus the `minDepth > maxDepth` abort guard.
 */
export function getProjection<T>(
    items: readonly FlattenedTreeItem<T>[],
    activeId: string,
    overId: string,
    dragOffsetX: number,
    indentWidth: number,
    treeMaxDepth: number,
): TreeProjection {
    const overIndex = items.findIndex((i) => i.id === overId);
    const activeIndex = items.findIndex((i) => i.id === activeId);

    if (activeIndex < 0 || overIndex < 0) {
        return {
            depth: 0,
            minDepth: 0,
            maxDepth: 0,
            parentId: null,
            depthClamped: false,
            dropAllowed: false,
        };
    }

    const activeItem = items[activeIndex];
    const reordered = arrayMove([...items], activeIndex, overIndex);

    const previousItem = reordered[overIndex - 1];
    const nextItem = reordered[overIndex + 1];

    const safeIndent = Math.max(1, indentWidth);
    const dragDepth = Math.round(dragOffsetX / safeIndent);
    const rawProjectedDepth = activeItem.depth + dragDepth;

    // CRITICAL INVARIANT (`R4.1 §4.4`):
    // A dragged subtree of height H placed at 0-based depth D reaches leaf depth D + H.
    // Enforce D + H <= treeMaxDepth - 1 so saving never violates NavTree.max_depth or MAX_TREE_DEPTH.
    const normalizedMaxLevels = Math.max(1, treeMaxDepth);
    const subtreeHeight = getSubtreeHeight(activeItem.node);
    const absoluteMaxZeroBasedDepth = normalizedMaxLevels - 1 - subtreeHeight;

    if (absoluteMaxZeroBasedDepth < 0) {
        return {
            depth: activeItem.depth,
            minDepth: 0,
            maxDepth: -1,
            parentId: activeItem.parentId,
            depthClamped: true,
            dropAllowed: false,
        };
    }

    const structuralMaxDepth = previousItem ? previousItem.depth + 1 : 0;
    const maxDepth = Math.min(structuralMaxDepth, absoluteMaxZeroBasedDepth);
    const minDepth = nextItem ? nextItem.depth : 0;

    // Guard: if a tall dragged subtree cannot legally sit between `previousItem` and `nextItem`
    // without violating `treeMaxDepth`, abort the drop cleanly.
    if (minDepth > maxDepth) {
        return {
            depth: activeItem.depth,
            minDepth,
            maxDepth,
            parentId: activeItem.parentId,
            depthClamped: true,
            dropAllowed: false,
        };
    }

    const clampedDepth = Math.max(minDepth, Math.min(rawProjectedDepth, maxDepth));
    const depthClamped =
        rawProjectedDepth > absoluteMaxZeroBasedDepth &&
        structuralMaxDepth > absoluteMaxZeroBasedDepth;

    let parentId: string | null = null;
    if (clampedDepth === 0 || !previousItem) {
        parentId = null;
    } else if (clampedDepth === previousItem.depth) {
        parentId = previousItem.parentId;
    } else if (clampedDepth > previousItem.depth) {
        parentId = previousItem.id;
    } else {
        const sibling = reordered
            .slice(0, overIndex)
            .reverse()
            .find((item) => item.depth === clampedDepth);
        parentId = sibling ? sibling.parentId : null;
    }

    return {
        depth: clampedDepth,
        minDepth,
        maxDepth,
        parentId,
        depthClamped,
        dropAllowed: true,
    };
}

/**
 * Rebuilds a nested tree in a single O(N) pass from flattened items.
 * Preserves children of collapsed nodes (or nodes whose descendants were omitted from `flattenedItems`).
 */
export function buildTree<T>(
    flattenedItems: readonly FlattenedTreeItem<T>[],
    preserveChildrenForIds?: ReadonlySet<string>,
): TreeItemNode<T>[] {
    const rootChildren: TreeItemNode<T>[] = [];
    const byId = new Map<string, TreeItemNode<T>>();

    for (const item of flattenedItems) {
        const keepHiddenChildren =
            Boolean(item.node.collapsed) || Boolean(preserveChildrenForIds?.has(item.id));
        const clone: TreeItemNode<T> = {
            ...item.node,
            children: keepHiddenChildren ? cloneTreeNodes(item.node.children) : [],
        };
        byId.set(item.id, clone);
    }

    for (const item of flattenedItems) {
        const current = byId.get(item.id)!;
        if (item.parentId === null) {
            rootChildren.push(current);
        } else {
            const parent = byId.get(item.parentId);
            if (parent) {
                parent.children.push(current);
            } else {
                rootChildren.push(current);
            }
        }
    }

    return rootChildren;
}

function cloneTreeNodes<T>(nodes: readonly TreeItemNode<T>[]): TreeItemNode<T>[] {
    return nodes.map((n) => ({
        ...n,
        children: cloneTreeNodes(n.children),
    }));
}

/**
 * Pure helper applying a validated `TreeProjection` drop from `activeId` onto `overId`,
 * preserving the dragged node's intact child subtree and rejecting disallowed drops.
 */
export function applyTreeDrop<T>(
    tree: readonly TreeItemNode<T>[],
    activeId: string,
    overId: string,
    projection: TreeProjection,
): TreeItemNode<T>[] {
    if (!projection.dropAllowed) {
        return cloneTreeNodes(tree);
    }

    // Flatten while stripping activeId's visible descendants so activeId's entire subtree moves atomically.
    const visibleFlat = flattenTree(tree);
    const activeRemoved = removeChildrenOf(visibleFlat, [activeId]);
    const activeIndex = activeRemoved.findIndex((i) => i.id === activeId);
    const overIndex = activeRemoved.findIndex((i) => i.id === overId);

    if (activeIndex < 0 || overIndex < 0) {
        return cloneTreeNodes(tree);
    }

    const updated = activeRemoved.map((item) =>
        item.id === activeId
            ? {
                  ...item,
                  depth: projection.depth,
                  parentId: projection.parentId,
              }
            : item,
    );

    const moved = arrayMove(updated, activeIndex, overIndex);

    // Ensure target parent is expanded if we dropped into a collapsed parent? No, collapsed parents
    // shouldn't lose their existing children — preserve children for `activeId` AND any collapsed nodes.
    const preserveSet = new Set<string>([activeId]);
    return buildTree(moved, preserveSet);
}

/**
 * Finds a node by ID anywhere in a tree (including inside collapsed subtrees).
 */
export function findTreeNode<T>(
    items: readonly TreeItemNode<T>[],
    id: string,
): TreeItemNode<T> | null {
    for (const item of items) {
        if (item.id === id) return item;
        const found = findTreeNode(item.children, id);
        if (found) return found;
    }
    return null;
}

/**
 * Computes ancestor path from root down to `targetId` (excluding `targetId` itself).
 */
export function findAncestorChain<T>(
    items: readonly TreeItemNode<T>[],
    targetId: string,
): TreeItemNode<T>[] | null {
    for (const item of items) {
        if (item.id === targetId) return [];
        const sub = findAncestorChain(item.children, targetId);
        if (sub !== null) {
            return [item, ...sub];
        }
    }
    return null;
}

interface NodeLocation<T> {
    siblings: TreeItemNode<T>[];
    index: number;
    parent: TreeItemNode<T> | null;
    grandParentSiblings: TreeItemNode<T>[] | null;
    parentIndex: number;
    depth: number;
}

function locateNode<T>(
    items: TreeItemNode<T>[],
    targetId: string,
    parent: TreeItemNode<T> | null = null,
    grandParentSiblings: TreeItemNode<T>[] | null = null,
    parentIndex = -1,
    depth = 0,
): NodeLocation<T> | null {
    for (let i = 0; i < items.length; i += 1) {
        const node = items[i];
        if (node.id === targetId) {
            return {
                siblings: items,
                index: i,
                parent,
                grandParentSiblings,
                parentIndex,
                depth,
            };
        }
        const nested = locateNode(node.children, targetId, node, items, i, depth + 1);
        if (nested) return nested;
    }
    return null;
}

/**
 * `Alt + ArrowUp`: Swaps node with its previous sibling (`R4.1 §4.5`).
 */
export function moveTreeItemUp<T>(
    tree: readonly TreeItemNode<T>[],
    id: string,
): TreeMutationResult<T> {
    const next = cloneTreeNodes(tree);
    const loc = locateNode(next, id);
    if (!loc || loc.index === 0) {
        const label = loc?.siblings[loc.index]?.label ?? id;
        return {
            tree: next,
            moved: false,
            announcement: `${label} is already at the top of level ${loc ? loc.depth + 1 : 1}.`,
        };
    }

    const [item] = loc.siblings.splice(loc.index, 1);
    loc.siblings.splice(loc.index - 1, 0, item);
    return {
        tree: next,
        moved: true,
        announcement: `Moved ${item.label} up to position ${loc.index} of ${loc.siblings.length} at level ${loc.depth + 1}.`,
    };
}

/**
 * `Alt + ArrowDown`: Swaps node with its next sibling (`R4.1 §4.5`).
 */
export function moveTreeItemDown<T>(
    tree: readonly TreeItemNode<T>[],
    id: string,
): TreeMutationResult<T> {
    const next = cloneTreeNodes(tree);
    const loc = locateNode(next, id);
    if (!loc || loc.index >= loc.siblings.length - 1) {
        const label = loc?.siblings[loc.index]?.label ?? id;
        return {
            tree: next,
            moved: false,
            announcement: `${label} is already at the bottom of level ${loc ? loc.depth + 1 : 1}.`,
        };
    }

    const [item] = loc.siblings.splice(loc.index, 1);
    loc.siblings.splice(loc.index + 1, 0, item);
    return {
        tree: next,
        moved: true,
        announcement: `Moved ${item.label} down to position ${loc.index + 2} of ${loc.siblings.length} at level ${loc.depth + 1}.`,
    };
}

/**
 * `Alt + ArrowRight` (Indent): Moves node as the last child of its immediately preceding
 * sibling, enforcing `depth + 1 + subtreeHeight < maxDepth` (`R4.1 §4.5`).
 */
export function indentTreeItem<T>(
    tree: readonly TreeItemNode<T>[],
    id: string,
    maxDepth: number,
): TreeMutationResult<T> {
    const next = cloneTreeNodes(tree);
    const loc = locateNode(next, id);
    if (!loc) {
        return { tree: next, moved: false, announcement: '' };
    }
    const item = loc.siblings[loc.index];
    if (loc.index === 0) {
        return {
            tree: next,
            moved: false,
            announcement: `Cannot nest ${item.label}: no preceding sibling to nest inside.`,
        };
    }

    const subtreeHeight = getSubtreeHeight(item);
    const newDepth = loc.depth + 1;
    const normalizedMaxLevels = Math.max(1, maxDepth);
    if (newDepth + subtreeHeight >= normalizedMaxLevels) {
        return {
            tree: next,
            moved: false,
            announcement: `Cannot nest ${item.label}: maximum depth of ${normalizedMaxLevels} reached.`,
        };
    }

    const newParent = loc.siblings[loc.index - 1];
    loc.siblings.splice(loc.index, 1);
    newParent.collapsed = false;
    newParent.children.push(item);

    return {
        tree: next,
        moved: true,
        announcement: `Nested ${item.label} inside ${newParent.label} at level ${newDepth + 1}.`,
    };
}

/**
 * `Alt + ArrowLeft` (Outdent): Moves node directly after its current parent at `depth - 1` (`R4.1 §4.5`).
 */
export function outdentTreeItem<T>(
    tree: readonly TreeItemNode<T>[],
    id: string,
): TreeMutationResult<T> {
    const next = cloneTreeNodes(tree);
    const loc = locateNode(next, id);
    if (!loc || !loc.parent || !loc.grandParentSiblings) {
        const label = loc?.siblings[loc.index]?.label ?? id;
        return {
            tree: next,
            moved: false,
            announcement: `${label} is already at the root level.`,
        };
    }

    const [item] = loc.siblings.splice(loc.index, 1);
    loc.grandParentSiblings.splice(loc.parentIndex + 1, 0, item);
    return {
        tree: next,
        moved: true,
        announcement: `Moved ${item.label} out of ${loc.parent.label} to level ${loc.depth}.`,
    };
}

/**
 * Toggles collapsed state for a single node by ID.
 */
export function toggleTreeItemCollapsed<T>(
    tree: readonly TreeItemNode<T>[],
    id: string,
    forceCollapsed?: boolean,
): TreeItemNode<T>[] {
    return tree.map((node) => {
        if (node.id === id) {
            return {
                ...node,
                collapsed: forceCollapsed ?? !node.collapsed,
                children: node.children,
            };
        }
        if (node.children.length > 0) {
            return {
                ...node,
                children: toggleTreeItemCollapsed(node.children, id, forceCollapsed),
            };
        }
        return node;
    });
}

/**
 * Expands or collapses every branch in the tree.
 */
export function setAllTreeCollapsed<T>(
    tree: readonly TreeItemNode<T>[],
    collapsed: boolean,
): TreeItemNode<T>[] {
    return tree.map((node) => ({
        ...node,
        collapsed: node.children.length > 0 ? collapsed : false,
        children: setAllTreeCollapsed(node.children, collapsed),
    }));
}

/**
 * Removes a node (and its subtree) by ID anywhere in the tree.
 */
export function removeTreeItem<T>(
    tree: readonly TreeItemNode<T>[],
    id: string,
): TreeItemNode<T>[] {
    return tree
        .filter((node) => node.id !== id)
        .map((node) => ({
            ...node,
            children: removeTreeItem(node.children, id),
        }));
}

/**
 * Updates a node's properties by ID anywhere in the tree.
 */
export function updateTreeItem<T>(
    tree: readonly TreeItemNode<T>[],
    id: string,
    updater: (node: TreeItemNode<T>) => TreeItemNode<T>,
): TreeItemNode<T>[] {
    return tree.map((node) => {
        if (node.id === id) {
            return updater(node);
        }
        if (node.children.length > 0) {
            return {
                ...node,
                children: updateTreeItem(node.children, id, updater),
            };
        }
        return node;
    });
}

/**
 * Appends a child item under `parentId` (or to root when `parentId === null`), expanding `parentId`.
 */
export function appendTreeChild<T>(
    tree: readonly TreeItemNode<T>[],
    parentId: string | null,
    child: TreeItemNode<T>,
): TreeItemNode<T>[] {
    if (parentId === null) {
        return [...cloneTreeNodes(tree), child];
    }
    return tree.map((node) => {
        if (node.id === parentId) {
            return {
                ...node,
                collapsed: false,
                children: [...node.children, child],
            };
        }
        if (node.children.length > 0) {
            return {
                ...node,
                children: appendTreeChild(node.children, parentId, child),
            };
        }
        return node;
    });
}

/**
 * Exact client-side mirror of `crates/stoke-core/src/models/tree.rs::build_resolved_uri`
 * so `TreeBuilder` shows exact live `PATH AFTER DROP` previews while dragging!
 */
export function computeProjectedUri(
    routePattern: string,
    parentUri: string,
    slug: string,
): string {
    const cleanSlug = slug.replace(/^\/+|\/+$/g, '');
    const substituted = routePattern
        .replace('{parent_uri}', parentUri)
        .replace('{slug}', cleanSlug);

    let collapsed = substituted.startsWith('/') ? '' : '/';
    let prevSlash = false;
    for (const ch of substituted) {
        if (ch === '/') {
            if (!prevSlash) collapsed += '/';
            prevSlash = true;
        } else {
            collapsed += ch;
            prevSlash = false;
        }
    }

    if (collapsed.length > 1 && collapsed.endsWith('/')) {
        collapsed = collapsed.slice(0, -1);
    }
    return collapsed || '/';
}
