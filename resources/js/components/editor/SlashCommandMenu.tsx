import * as React from 'react';
import { createPortal } from 'react-dom';
import {
    autoUpdate,
    computePosition,
    flip,
    offset,
    shift,
    type VirtualElement,
} from '@floating-ui/dom';
import { Extension, type Editor, type Range } from '@tiptap/core';
import { PluginKey } from '@tiptap/pm/state';
import Suggestion, {
    exitSuggestion,
    type SuggestionKeyDownProps,
    type SuggestionProps,
} from '@tiptap/suggestion';
import {
    Code2,
    Heading2,
    Heading3,
    Image as ImageIcon,
    List,
    ListOrdered,
    Minus,
    Plus,
    Quote,
    Table as TableIcon,
    type LucideIcon,
} from 'lucide-react';
import { buildBlockDefaultValues, iconForBlock } from '@/components/editor/blockIcons';
import {
    useStudioFloatingZIndex,
    useStudioPortalContainer,
} from '@/components/studio/StudioPortalContext';
import { Kbd } from '@/components/ui/kbd';
import { cn } from '@/lib/utils';
import type { ResolvedBlockDef } from '@/types/blueprint';

export const SLASH_COMMAND_PLUGIN_KEY = new PluginKey('stokeSlashCommand');

export function exitSlashSuggestion(view: Editor['view']): void {
    exitSuggestion(view, SLASH_COMMAND_PLUGIN_KEY);
}

export interface SlashCommandItem {
    id: string;
    group: 'basic' | 'set';
    title: string;
    keywords: string[];
    shortcut?: string;
    icon: LucideIcon;
    block?: ResolvedBlockDef;
    run: (editor: Editor, range: Range) => void;
}

export interface SlashMenuState {
    open: boolean;
    query: string;
    items: SlashCommandItem[];
    range: Range | null;
    clientRect: (() => DOMRect | null) | null;
    command: ((item: SlashCommandItem) => void) | null;
}

export interface SlashMenuHandle {
    onKeyDown: (props: SuggestionKeyDownProps) => boolean;
}

/**
 * Builds the complete `/` Slash Command catalog combining prose blocks and Blueprint-allowed
 * inline block sets (`frame:md5jaw9bkw`).
 */
export function buildSlashCommandItems(
    blocks: readonly ResolvedBlockDef[],
    onTriggerImageUpload: () => void,
): SlashCommandItem[] {
    const basics: SlashCommandItem[] = [
        {
            id: 'basic:heading2',
            group: 'basic',
            title: 'Heading 2',
            keywords: ['h2', 'heading', 'title', 'section'],
            shortcut: '##',
            icon: Heading2,
            run: (editor, range) => {
                editor.chain().focus().deleteRange(range).setHeading({ level: 2 }).run();
            },
        },
        {
            id: 'basic:codeBlock',
            group: 'basic',
            title: 'Code Block',
            keywords: ['code', 'snippet', 'pre', 'fenced'],
            shortcut: '```',
            icon: Code2,
            run: (editor, range) => {
                editor.chain().focus().deleteRange(range).setCodeBlock().run();
            },
        },
        {
            id: 'basic:image',
            group: 'basic',
            title: 'Image',
            keywords: ['image', 'photo', 'picture', 'media', 'upload'],
            shortcut: '⌘⇧I',
            icon: ImageIcon,
            run: (editor, range) => {
                editor.chain().focus().deleteRange(range).run();
                onTriggerImageUpload();
            },
        },
        {
            id: 'basic:table',
            group: 'basic',
            title: 'Table',
            keywords: ['table', 'grid', 'rows', 'columns'],
            shortcut: '⌘⇧T',
            icon: TableIcon,
            run: (editor, range) => {
                editor
                    .chain()
                    .focus()
                    .deleteRange(range)
                    .insertTable({ rows: 3, cols: 3, withHeaderRow: true })
                    .run();
            },
        },
        {
            id: 'basic:heading3',
            group: 'basic',
            title: 'Heading 3',
            keywords: ['h3', 'heading', 'subheading'],
            shortcut: '###',
            icon: Heading3,
            run: (editor, range) => {
                editor.chain().focus().deleteRange(range).setHeading({ level: 3 }).run();
            },
        },
        {
            id: 'basic:bulletList',
            group: 'basic',
            title: 'Bullet List',
            keywords: ['list', 'ul', 'bullets', 'unordered'],
            shortcut: '-',
            icon: List,
            run: (editor, range) => {
                editor.chain().focus().deleteRange(range).toggleBulletList().run();
            },
        },
        {
            id: 'basic:orderedList',
            group: 'basic',
            title: 'Numbered List',
            keywords: ['ordered', 'ol', 'numbered', 'steps'],
            shortcut: '1.',
            icon: ListOrdered,
            run: (editor, range) => {
                editor.chain().focus().deleteRange(range).toggleOrderedList().run();
            },
        },
        {
            id: 'basic:blockquote',
            group: 'basic',
            title: 'Quote',
            keywords: ['quote', 'blockquote', 'citation'],
            shortcut: '>',
            icon: Quote,
            run: (editor, range) => {
                editor.chain().focus().deleteRange(range).toggleBlockquote().run();
            },
        },
        {
            id: 'basic:divider',
            group: 'basic',
            title: 'Divider',
            keywords: ['hr', 'divider', 'rule', 'separator'],
            shortcut: '---',
            icon: Minus,
            run: (editor, range) => {
                editor.chain().focus().deleteRange(range).setHorizontalRule().run();
            },
        },
    ];

    const sets: SlashCommandItem[] = blocks.map((block) => ({
        id: `set:${block.handle}`,
        group: 'set',
        title: block.title,
        keywords: [block.handle, block.title, block.description ?? ''].filter(Boolean),
        icon: iconForBlock(block),
        block,
        run: (editor, range) => {
            const defaults = buildBlockDefaultValues(block.fields);
            editor.chain().focus().deleteRange(range).insertStokeSet(block.handle, defaults).run();
        },
    }));

    return [...basics, ...sets];
}

/**
 * Fuzzy subsequence + substring filter for Slash Command queries (`/`).
 */
export function filterSlashCommandItems(
    items: readonly SlashCommandItem[],
    rawQuery: string,
): SlashCommandItem[] {
    const query = rawQuery.trim().toLowerCase();
    if (!query) return [...items];

    return items.filter((item) => {
        const haystacks = [item.title.toLowerCase(), ...item.keywords.map((k) => k.toLowerCase())];
        if (haystacks.some((h) => h.includes(query))) {
            return true;
        }
        // Lightweight fuzzy character-order match on title/handle.
        return haystacks.some((h) => {
            let qi = 0;
            for (let i = 0; i < h.length && qi < query.length; i += 1) {
                if (h[i] === query[qi]) qi += 1;
            }
            return qi === query.length;
        });
    });
}

export interface CreateSlashExtensionOptions {
    getItems: (query: string) => SlashCommandItem[];
    onStateChange: (next: SlashMenuState) => void;
    menuHandleRef: React.RefObject<SlashMenuHandle | null>;
}

/**
 * TipTap v3 `@tiptap/suggestion` Extension driving `/` slash commands without creating
 * a detached React root — updates React state inside `AesopEditor` so the popup mounts
 * natively into `useStudioPortalContainer()` (`R4.1 §2.2 Rule 1`).
 */
export function createSlashCommandExtension(opts: CreateSlashExtensionOptions): Extension {
    return Extension.create({
        name: 'stokeSlashCommand',

        addProseMirrorPlugins() {
            return [
                Suggestion<SlashCommandItem, SlashCommandItem>({
                    pluginKey: SLASH_COMMAND_PLUGIN_KEY,
                    editor: this.editor,
                    char: '/',
                    allowSpaces: false,
                    startOfLine: false,
                    items: ({ query }) => opts.getItems(query),
                    command: ({ editor, range, props }) => {
                        props.run(editor, range);
                    },
                    render: () => ({
                        onStart: (props: SuggestionProps<SlashCommandItem, SlashCommandItem>) => {
                            opts.onStateChange({
                                open: true,
                                query: props.query,
                                items: props.items,
                                range: props.range,
                                clientRect: props.clientRect ?? null,
                                command: props.command,
                            });
                        },
                        onUpdate: (props: SuggestionProps<SlashCommandItem, SlashCommandItem>) => {
                            opts.onStateChange({
                                open: true,
                                query: props.query,
                                items: props.items,
                                range: props.range,
                                clientRect: props.clientRect ?? null,
                                command: props.command,
                            });
                        },
                        onKeyDown: (props: SuggestionKeyDownProps) => {
                            if (props.event.key === 'Escape') {
                                // Tier 1 of 4-tier Escape chain (`R4.1 §2.2 Rule 4`):
                                // close ONLY the slash popup, keep cursor in editor and keep Slideout open.
                                props.event.preventDefault();
                                props.event.stopPropagation();
                                opts.onStateChange({
                                    open: false,
                                    query: '',
                                    items: [],
                                    range: null,
                                    clientRect: null,
                                    command: null,
                                });
                                return true;
                            }
                            return opts.menuHandleRef.current?.onKeyDown(props) ?? false;
                        },
                        onExit: () => {
                            opts.onStateChange({
                                open: false,
                                query: '',
                                items: [],
                                range: null,
                                clientRect: null,
                                command: null,
                            });
                        },
                    }),
                }),
            ];
        },
    });
}

export interface SlashCommandMenuProps {
    state: SlashMenuState;
    handleRef: React.MutableRefObject<SlashMenuHandle | null>;
    onDismiss?: () => void;
}

const COMPACT_BASIC_LIMIT = 4;
const COMPACT_SET_LIMIT = 3;

/**
 * Floating `/` Slash Command Menu popover matching Paraframe `frame:md5jaw9bkw`:
 * - Portaled into `useStudioPortalContainer()` with `data-stoke-floating-overlay=""` and
 *   `zIndex: useStudioFloatingZIndex()` so clicks & keyboard never conflict with `SlideoutDrawer`.
 * - Positioned with `@floating-ui/dom` (`strategy: 'fixed'`, `offset(8)`, `flip()`, `shift()`).
 * - Preserves ProseMirror focus & selection via `onMouseDown={(e) => e.preventDefault()}`.
 */
export function SlashCommandMenu({ state, handleRef, onDismiss }: SlashCommandMenuProps) {
    const portalContainer = useStudioPortalContainer();
    const floatingZIndex = useStudioFloatingZIndex();
    const floatingRef = React.useRef<HTMLDivElement | null>(null);
    const [coords, setCoords] = React.useState<{ x: number; y: number } | null>(null);
    const [selectedIndex, setSelectedIndex] = React.useState(0);
    const [showAllSets, setShowAllSets] = React.useState(false);

    const hasQuery = state.query.trim().length > 0;

    // Reset expansion and selection whenever the menu opens or query changes.
    React.useEffect(() => {
        setSelectedIndex(0);
        if (!state.open) {
            setShowAllSets(false);
        }
    }, [state.open, state.query]);

    // Capture-phase Tier 1 Escape handler bound on `window` with `stopImmediatePropagation()`
    // so Escape ALWAYS closes the slash menu first before Radix Dialog's `document` listener.
    React.useEffect(() => {
        if (!state.open || !onDismiss) return;
        const onKeyDown = (event: KeyboardEvent) => {
            if (event.key !== 'Escape') return;
            event.preventDefault();
            event.stopPropagation();
            event.stopImmediatePropagation();
            onDismiss();
        };
        window.addEventListener('keydown', onKeyDown, true);
        return () => window.removeEventListener('keydown', onKeyDown, true);
    }, [onDismiss, state.open]);

    const basicItems = React.useMemo(() => {
        const allBasics = state.items.filter((i) => i.group === 'basic');
        if (hasQuery) return allBasics;
        return showAllSets ? allBasics : allBasics.slice(0, COMPACT_BASIC_LIMIT);
    }, [hasQuery, showAllSets, state.items]);

    const allSetItems = React.useMemo(
        () => state.items.filter((i) => i.group === 'set'),
        [state.items],
    );

    const visibleSetItems = React.useMemo(() => {
        if (hasQuery || showAllSets) return allSetItems;
        return allSetItems.slice(0, COMPACT_SET_LIMIT);
    }, [allSetItems, hasQuery, showAllSets]);

    const orderedVisibleItems = React.useMemo(
        () => [...basicItems, ...visibleSetItems],
        [basicItems, visibleSetItems],
    );

    const hiddenSetsCount = !hasQuery && !showAllSets ? allSetItems.length - visibleSetItems.length : 0;
    const showTwoColumns = !hasQuery && allSetItems.length > 0;

    // Clamp active highlight index when filtered list shrinks.
    React.useEffect(() => {
        if (selectedIndex >= orderedVisibleItems.length && orderedVisibleItems.length > 0) {
            setSelectedIndex(0);
        }
    }, [orderedVisibleItems.length, selectedIndex]);

    const executeItem = React.useCallback(
        (item: SlashCommandItem | undefined) => {
            if (!item || !state.command) return;
            state.command(item);
        },
        [state],
    );

    // Expose imperative keyboard navigation to `@tiptap/suggestion`'s `onKeyDown`.
    React.useEffect(() => {
        handleRef.current = {
            onKeyDown: ({ event }) => {
                if (!state.open || orderedVisibleItems.length === 0) return false;

                if (event.key === 'ArrowDown') {
                    event.preventDefault();
                    setSelectedIndex((prev) => (prev + 1) % orderedVisibleItems.length);
                    return true;
                }
                if (event.key === 'ArrowUp') {
                    event.preventDefault();
                    setSelectedIndex(
                        (prev) =>
                            (prev - 1 + orderedVisibleItems.length) % orderedVisibleItems.length,
                    );
                    return true;
                }
                if (event.key === 'ArrowRight' && showTwoColumns) {
                    const current = orderedVisibleItems[selectedIndex];
                    if (current?.group === 'basic' && visibleSetItems.length > 0) {
                        event.preventDefault();
                        const nextOffset = Math.min(selectedIndex, visibleSetItems.length - 1);
                        setSelectedIndex(basicItems.length + nextOffset);
                        return true;
                    }
                }
                if (event.key === 'ArrowLeft' && showTwoColumns) {
                    const current = orderedVisibleItems[selectedIndex];
                    if (current?.group === 'set' && basicItems.length > 0) {
                        event.preventDefault();
                        const colIdx = selectedIndex - basicItems.length;
                        setSelectedIndex(Math.min(colIdx, basicItems.length - 1));
                        return true;
                    }
                }
                if (event.key === 'Enter' || event.key === 'Tab') {
                    event.preventDefault();
                    executeItem(orderedVisibleItems[selectedIndex]);
                    return true;
                }
                return false;
            },
        };
        return () => {
            handleRef.current = null;
        };
    }, [
        basicItems.length,
        executeItem,
        handleRef,
        orderedVisibleItems,
        selectedIndex,
        showTwoColumns,
        state.open,
        visibleSetItems.length,
    ]);

    // Position using `@floating-ui/dom` (`strategy: 'fixed'`).
    React.useEffect(() => {
        if (!state.open || !state.clientRect || !floatingRef.current) {
            setCoords(null);
            return;
        }

        const floatingEl = floatingRef.current;
        const getRect = state.clientRect;
        const virtualEl: VirtualElement = {
            getBoundingClientRect: () =>
                getRect() ??
                ({
                    x: 0,
                    y: 0,
                    width: 0,
                    height: 0,
                    top: 0,
                    right: 0,
                    bottom: 0,
                    left: 0,
                    toJSON: () => ({}),
                } as DOMRect),
        };

        const update = () => {
            void computePosition(virtualEl, floatingEl, {
                strategy: 'fixed',
                placement: 'bottom-start',
                middleware: [offset(8), flip({ padding: 8 }), shift({ padding: 8 })],
            }).then(({ x, y }) => {
                setCoords({ x, y });
            });
        };

        update();
        const cleanup = autoUpdate(virtualEl, floatingEl, update);
        return () => cleanup();
    }, [state.clientRect, state.open, state.query, showAllSets]);

    if (!state.open || !portalContainer) {
        return null;
    }

    const renderItemRow = (item: SlashCommandItem, flatIndex: number) => {
        const Icon = item.icon;
        const active = flatIndex === selectedIndex;

        return (
            <button
                key={item.id}
                type="button"
                role="option"
                aria-selected={active}
                data-slash-item={item.id}
                onMouseDown={(e) => {
                    // Critical (`R4.1 §2.2 Rule 3`): keep ProseMirror focused & selection intact.
                    e.preventDefault();
                }}
                onMouseEnter={() => setSelectedIndex(flatIndex)}
                onClick={() => executeItem(item)}
                className={cn(
                    'flex w-full items-center gap-2.5 rounded-md px-2 py-1.5 text-left text-[13px] transition-colors cursor-pointer',
                    active
                        ? 'bg-subtle text-ink'
                        : 'text-ink-secondary hover:bg-subtle/70 hover:text-ink',
                )}
            >
                <span
                    className={cn(
                        'grid h-6 w-6 shrink-0 place-items-center rounded-sm border bg-surface',
                        active ? 'border-border-accent-soft text-signal-strong' : 'border-border text-ink-muted',
                    )}
                >
                    <Icon className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />
                </span>
                <span className="min-w-0 flex-1 truncate font-medium">{item.title}</span>
                {item.shortcut && <Kbd className="shrink-0">{item.shortcut}</Kbd>}
            </button>
        );
    };

    return createPortal(
        <div
            ref={floatingRef}
            role="listbox"
            aria-label="Insert block menu"
            data-stoke-floating-overlay=""
            data-testid="aesop-slash-menu"
            style={{
                position: 'fixed',
                left: coords ? `${coords.x}px` : 0,
                top: coords ? `${coords.y}px` : 0,
                zIndex: floatingZIndex,
            }}
            className={cn(
                'rounded-lg border border-border bg-elevated p-2 text-ink shadow-md',
                showTwoColumns
                    ? 'w-[420px] max-w-[calc(100vw-2rem)]'
                    : 'w-[280px] max-w-[calc(100vw-2rem)]',
            )}
        >
            {orderedVisibleItems.length === 0 ? (
                <div className="px-3 py-4 text-center text-xs text-ink-muted">
                    No blocks match &ldquo;{state.query}&rdquo;.
                </div>
            ) : showTwoColumns ? (
                <div className="grid grid-cols-2 gap-2">
                    <div className="space-y-0.5">
                        <div className="px-2 pb-1 pt-0.5 text-[10.5px] font-medium uppercase tracking-[0.6px] text-ink-muted">
                            Basic blocks
                        </div>
                        {basicItems.map((item, idx) => renderItemRow(item, idx))}
                    </div>

                    <div className="space-y-0.5 border-l border-border pl-2">
                        <div className="px-2 pb-1 pt-0.5 text-[10.5px] font-medium uppercase tracking-[0.6px] text-ink-muted">
                            Inline sets
                        </div>
                        {visibleSetItems.map((item, idx) =>
                            renderItemRow(item, basicItems.length + idx),
                        )}
                        {hiddenSetsCount > 0 && (
                            <button
                                type="button"
                                onMouseDown={(e) => e.preventDefault()}
                                onClick={() => setShowAllSets(true)}
                                className="flex w-full items-center gap-2.5 rounded-md px-2 py-1.5 text-left text-[13px] text-ink-muted transition-colors hover:bg-subtle hover:text-ink cursor-pointer"
                            >
                                <span className="grid h-6 w-6 shrink-0 place-items-center rounded-sm border border-border bg-surface text-ink-muted">
                                    <Plus className="h-3.5 w-3.5" aria-hidden="true" />
                                </span>
                                <span>All {allSetItems.length} sets…</span>
                            </button>
                        )}
                    </div>
                </div>
            ) : (
                <div className="max-h-72 space-y-0.5 overflow-y-auto">
                    {basicItems.length > 0 && (
                        <>
                            <div className="px-2 pb-1 pt-0.5 text-[10.5px] font-medium uppercase tracking-[0.6px] text-ink-muted">
                                Basic blocks
                            </div>
                            {basicItems.map((item, idx) => renderItemRow(item, idx))}
                        </>
                    )}
                    {visibleSetItems.length > 0 && (
                        <>
                            <div className="px-2 pb-1 pt-2 text-[10.5px] font-medium uppercase tracking-[0.6px] text-ink-muted">
                                Inline sets
                            </div>
                            {visibleSetItems.map((item, idx) =>
                                renderItemRow(item, basicItems.length + idx),
                            )}
                        </>
                    )}
                </div>
            )}
        </div>,
        portalContainer,
    );
}
