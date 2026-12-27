import * as React from 'react';
import { router, usePage } from '@inertiajs/react';
import {
    Compass,
    Crosshair,
    FileText,
    Image as ImageIcon,
    Layers,
    LayoutTemplate,
    Plus,
    Search,
} from 'lucide-react';
import { AiIcon } from '@/components/icons/AiIcon';
import { StatusChip } from '@/components/studio/StatusChip';
import {
    Command,
    CommandEmpty,
    CommandGroup,
    CommandInput,
    CommandItem,
    CommandList,
} from '@/components/ui/command';
import { Kbd } from '@/components/ui/kbd';
import { cn } from '@/lib/utils';
import type { SharedPageProps } from '@/types/inertia';

export interface SearchEntryHit {
    id: string;
    title: string;
    slug: string;
    collection: string;
    collectionTitle: string;
    status: string;
    url: string;
    snippet?: string | null;
}

export interface SearchCollectionHit {
    handle: string;
    title: string;
    entryCount: number;
    routePattern?: string | null;
    url: string;
}

export interface SearchBlueprintHit {
    key: string;
    handle: string;
    namespace: string;
    title: string;
    url: string;
}

export interface SearchAssetHit {
    path: string;
    filename: string;
    dimensions?: string | null;
    sizeLabel?: string | null;
    mime?: string | null;
    thumbUrl?: string | null;
    url: string;
}

export interface SearchActionHit {
    id: string;
    title: string;
    subtitle?: string | null;
    icon: string;
    shortcut?: string | null;
    url: string;
}

export interface CpSearchResponse {
    query: string;
    tookMs: number;
    entries: SearchEntryHit[];
    collections: SearchCollectionHit[];
    blueprints: SearchBlueprintHit[];
    assets: SearchAssetHit[];
    actions: SearchActionHit[];
}

interface RecentPaletteItem {
    id: string;
    title: string;
    subtitle?: string;
    url: string;
    kind: 'entry' | 'collection' | 'asset' | 'action' | 'blueprint';
}

const RECENT_STORAGE_KEY = 'stoke-palette-recent';
const MAX_RECENT_ITEMS = 5;

function readRecentItems(): RecentPaletteItem[] {
    if (typeof window === 'undefined') {
        return [];
    }
    try {
        const raw = window.localStorage.getItem(RECENT_STORAGE_KEY);
        if (!raw) return [];
        const parsed = JSON.parse(raw) as unknown;
        if (!Array.isArray(parsed)) return [];
        return parsed.filter(
            (item): item is RecentPaletteItem =>
                Boolean(item) &&
                typeof item === 'object' &&
                typeof (item as RecentPaletteItem).id === 'string' &&
                typeof (item as RecentPaletteItem).title === 'string' &&
                typeof (item as RecentPaletteItem).url === 'string',
        );
    } catch {
        return [];
    }
}

function saveRecentItem(item: RecentPaletteItem): void {
    if (typeof window === 'undefined') {
        return;
    }
    try {
        const existing = readRecentItems().filter((entry) => entry.url !== item.url);
        const next = [item, ...existing].slice(0, MAX_RECENT_ITEMS);
        window.localStorage.setItem(RECENT_STORAGE_KEY, JSON.stringify(next));
    } catch {
        // Ignore storage quota errors.
    }
}

/**
 * Safely renders matched query terms inside text using Coral underline `<mark>` spans
 * without `dangerouslySetInnerHTML`.
 */
function HighlightedText({ text, query }: { text: string; query: string }) {
    const trimmed = query.trim();
    if (!trimmed) {
        return <span className="truncate">{text}</span>;
    }

    const tokens = trimmed
        .split(/\s+/)
        .map((t) => t.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'))
        .filter((t) => t.length > 0);
    if (tokens.length === 0) {
        return <span className="truncate">{text}</span>;
    }

    const regex = new RegExp(`(${tokens.join('|')})`, 'gi');
    const parts = text.split(regex);

    return (
        <span className="truncate">
            {parts.map((part, idx) =>
                idx % 2 === 1 ? (
                    <mark
                        key={idx}
                        className="bg-transparent font-semibold text-inherit underline decoration-signal-strong decoration-2 underline-offset-[3px]"
                    >
                        {part}
                    </mark>
                ) : (
                    <React.Fragment key={idx}>{part}</React.Fragment>
                ),
            )}
        </span>
    );
}

function AssetThumb({ src }: { src?: string | null }) {
    const [failed, setFailed] = React.useState(false);

    React.useEffect(() => {
        setFailed(false);
    }, [src]);

    return (
        <span className="grid h-6 w-6 shrink-0 place-items-center overflow-hidden rounded-sm border border-border-strong bg-subtle text-ink-muted">
            {src && !failed ? (
                <img
                    src={src}
                    alt=""
                    onError={() => setFailed(true)}
                    className="h-full w-full object-cover"
                />
            ) : (
                <ImageIcon className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />
            )}
        </span>
    );
}

function ActionIcon({ icon }: { icon: string }) {
    switch (icon) {
        case 'plus':
            return <Plus className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />;
        case 'crosshair':
            return <Crosshair className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />;
        case 'sparkles':
            return <AiIcon className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />;
        case 'layers':
            return <Layers className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />;
        default:
            return <Compass className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />;
    }
}

export interface CommandPaletteProps {
    open: boolean;
    onOpenChange: (open: boolean) => void;
    onNavigate?: (url: string, options?: { slideout?: boolean }) => void;
}

/**
 * Global Control Panel Command Palette (`Cmd+K` / `Ctrl+K`) matching Paraframe `frame:w2za92zq36`.
 *
 * - Stacked at `z-[130]` (`R4.1 §5.2`), dimmed backdrop with NO blur.
 * - 640px centered surface near top (`top-24`), 12px radius (`rounded-lg`).
 * - Backed by `GET /cp/api/search?q=...` (debounced 120ms, abortable) with grouped
 *   Entries, Collections, Blueprints, Assets, and Actions results.
 */
export function CommandPalette({ open, onOpenChange, onNavigate }: CommandPaletteProps) {
    const page = usePage<SharedPageProps>();
    const cpPrefix = page.props.brand?.cpPrefix || '/cp';
    const collections = page.props.nav?.collections ?? [];

    const [query, setQuery] = React.useState('');
    const [loading, setLoading] = React.useState(false);
    const [results, setResults] = React.useState<CpSearchResponse | null>(null);
    const [recentItems, setRecentItems] = React.useState<RecentPaletteItem[]>([]);
    const [selectedValue, setSelectedValue] = React.useState('');
    const inputRef = React.useRef<HTMLInputElement>(null);
    const slideoutModRef = React.useRef(false);

    React.useEffect(() => {
        if (open) {
            setRecentItems(readRecentItems());
            requestAnimationFrame(() => inputRef.current?.focus());
        } else {
            setQuery('');
            setResults(null);
            setLoading(false);
        }
    }, [open]);

    React.useEffect(() => {
        if (!open) return;

        const trimmed = query.trim();
        if (!trimmed) {
            setResults(null);
            setLoading(false);
            return;
        }

        const controller = new AbortController();
        setLoading(true);
        const timer = setTimeout(async () => {
            try {
                const response = await fetch(
                    `${cpPrefix}/api/search?q=${encodeURIComponent(trimmed)}`,
                    {
                        headers: {
                            Accept: 'application/json',
                            'X-Requested-With': 'XMLHttpRequest',
                        },
                        credentials: 'same-origin',
                        signal: controller.signal,
                    },
                );
                if (!response.ok) {
                    setResults({
                        query: trimmed,
                        tookMs: 0,
                        entries: [],
                        collections: [],
                        blueprints: [],
                        assets: [],
                        actions: [],
                    });
                    return;
                }
                const payload = (await response.json()) as CpSearchResponse;
                setResults(payload);
            } catch (err: unknown) {
                if (err instanceof DOMException && err.name === 'AbortError') {
                    return;
                }
                setResults(null);
            } finally {
                if (!controller.signal.aborted) {
                    setLoading(false);
                }
            }
        }, 120);

        return () => {
            clearTimeout(timer);
            controller.abort();
        };
    }, [open, query, cpPrefix]);

    React.useEffect(() => {
        if (!open) return;

        const handleKeyDown = (event: KeyboardEvent): void => {
            if (event.key === 'Escape') {
                event.preventDefault();
                event.stopPropagation();
                onOpenChange(false);
                return;
            }
            if (event.key === 'Enter' && (event.metaKey || event.ctrlKey)) {
                slideoutModRef.current = true;
            } else {
                slideoutModRef.current = false;
            }
        };

        window.addEventListener('keydown', handleKeyDown, true);
        return () => window.removeEventListener('keydown', handleKeyDown, true);
    }, [open, onOpenChange]);

    const navigateTo = React.useCallback(
        (item: RecentPaletteItem) => {
            const slideout = slideoutModRef.current;
            slideoutModRef.current = false;
            saveRecentItem(item);
            onOpenChange(false);
            if (onNavigate) {
                onNavigate(item.url, { slideout });
            } else {
                router.visit(item.url);
            }
        },
        [onNavigate, onOpenChange],
    );

    const defaultActions: SearchActionHit[] = React.useMemo(() => {
        const list: SearchActionHit[] = collections.slice(0, 3).map((col, idx) => ({
            id: `create-${col.handle}`,
            title: `Create ${col.title.replace(/s$/, '')}`,
            subtitle: `New entry in ${col.title}`,
            icon: 'plus',
            shortcut: idx === 0 ? '⌘N' : null,
            url: `${cpPrefix}/collections/${col.handle}/create`,
        }));
        list.push(
            {
                id: 'go-home',
                title: 'Go to Home',
                subtitle: 'Control Panel overview',
                icon: 'compass',
                shortcut: 'G H',
                url: cpPrefix,
            },
            {
                id: 'go-ai-inbox',
                title: 'Open AI / MCP Inbox',
                subtitle: 'Review agent-authored drafts and tool calls',
                icon: 'sparkles',
                shortcut: 'G I',
                url: `${cpPrefix}/ai-inbox`,
            },
        );
        return list;
    }, [collections, cpPrefix]);

    if (!open) {
        return null;
    }

    const trimmedQuery = query.trim();
    const entries = results?.entries ?? [];
    const matchedCollections = results?.collections ?? [];
    const blueprints = results?.blueprints ?? [];
    const assets = results?.assets ?? [];
    const actions = trimmedQuery ? (results?.actions ?? []) : defaultActions;
    const hasSearchResults =
        entries.length > 0 ||
        matchedCollections.length > 0 ||
        blueprints.length > 0 ||
        assets.length > 0 ||
        actions.length > 0;

    return (
        <div className="fixed inset-0 z-[130]" data-stoke-floating-overlay="">
            <div
                className="fixed inset-0 bg-scrim-light"
                aria-hidden="true"
                onClick={() => onOpenChange(false)}
            />
            <div
                role="dialog"
                aria-modal="true"
                aria-label="Command palette"
                className="fixed left-1/2 top-24 z-[131] w-[calc(100%-2rem)] max-w-[640px] -translate-x-1/2 overflow-hidden rounded-lg border border-border-strong bg-elevated shadow-dialog"
            >
                <Command
                    shouldFilter={false}
                    value={selectedValue}
                    onValueChange={setSelectedValue}
                    className="bg-elevated"
                >
                    <div className="flex h-[52px] items-center gap-2.5 border-b border-border pl-4 pr-3.5">
                        <Search
                            className="h-[18px] w-[18px] shrink-0 text-ink-muted"
                            strokeWidth={1.75}
                            aria-hidden="true"
                        />
                        <CommandInput
                            ref={inputRef}
                            value={query}
                            onValueChange={setQuery}
                            placeholder="Search entries, assets, settings…"
                            aria-label="Search entries, assets, blueprints, and actions"
                        />
                        <button
                            type="button"
                            onClick={() => onOpenChange(false)}
                            className="shrink-0 cursor-pointer"
                            aria-label="Close command palette"
                        >
                            <Kbd>esc</Kbd>
                        </button>
                    </div>

                    <CommandList>
                        {trimmedQuery && loading && !hasSearchResults && (
                            <div className="py-8 text-center text-sm text-ink-muted">
                                Searching…
                            </div>
                        )}

                        {trimmedQuery && !loading && !hasSearchResults && (
                            <CommandEmpty>
                                No results found for &ldquo;{trimmedQuery}&rdquo;.
                            </CommandEmpty>
                        )}

                        {!trimmedQuery && recentItems.length > 0 && (
                            <CommandGroup heading="Recent">
                                {recentItems.map((item) => (
                                    <CommandItem
                                        key={`recent-${item.url}`}
                                        value={`recent-${item.url}`}
                                        onSelect={() => navigateTo(item)}
                                    >
                                        <span className="grid h-6 w-6 shrink-0 place-items-center rounded-sm border border-border bg-surface text-ink-secondary">
                                            <FileText className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />
                                        </span>
                                        <div className="flex min-w-0 flex-1 items-center gap-2">
                                            <span className="truncate">{item.title}</span>
                                            {item.subtitle && (
                                                <span className="truncate text-[12.5px] text-ink-muted">
                                                    {item.subtitle}
                                                </span>
                                            )}
                                        </div>
                                        <Kbd className="opacity-70">↵</Kbd>
                                    </CommandItem>
                                ))}
                            </CommandGroup>
                        )}

                        {entries.length > 0 && (
                            <CommandGroup heading="Entries">
                                {entries.map((entry) => {
                                    const itemValue = `entry-${entry.id}`;
                                    const isSelected = selectedValue === itemValue;
                                    return (
                                        <CommandItem
                                            key={itemValue}
                                            value={itemValue}
                                            onSelect={() =>
                                                navigateTo({
                                                    id: entry.id,
                                                    title: entry.title,
                                                    subtitle: `in ${entry.collectionTitle}`,
                                                    url: entry.url,
                                                    kind: 'entry',
                                                })
                                            }
                                        >
                                            <span className="grid h-6 w-6 shrink-0 place-items-center rounded-sm border border-border bg-surface text-ink-secondary">
                                                <FileText
                                                    className="h-3.5 w-3.5"
                                                    strokeWidth={1.75}
                                                    aria-hidden="true"
                                                />
                                            </span>
                                            <div className="flex min-w-0 flex-1 items-center gap-2 whitespace-nowrap">
                                                <HighlightedText
                                                    text={entry.title}
                                                    query={trimmedQuery}
                                                />
                                                <StatusChip
                                                    status={entry.status}
                                                    bordered
                                                    size="sm"
                                                />
                                                <span className="truncate text-[12.5px] text-ink-muted">
                                                    in {entry.collectionTitle}
                                                </span>
                                            </div>
                                            {isSelected && <Kbd>↵</Kbd>}
                                        </CommandItem>
                                    );
                                })}
                            </CommandGroup>
                        )}

                        {matchedCollections.length > 0 && (
                            <CommandGroup heading="Collections">
                                {matchedCollections.map((col) => (
                                    <CommandItem
                                        key={`collection-${col.handle}`}
                                        value={`collection-${col.handle}`}
                                        onSelect={() =>
                                            navigateTo({
                                                id: col.handle,
                                                title: col.title,
                                                subtitle: `${col.entryCount} entries`,
                                                url: col.url,
                                                kind: 'collection',
                                            })
                                        }
                                    >
                                        <span className="grid h-6 w-6 shrink-0 place-items-center rounded-sm border border-border bg-surface text-ink-secondary">
                                            <Layers
                                                className="h-3.5 w-3.5"
                                                strokeWidth={1.75}
                                                aria-hidden="true"
                                            />
                                        </span>
                                        <div className="flex min-w-0 flex-1 items-center gap-2 whitespace-nowrap">
                                            <HighlightedText text={col.title} query={trimmedQuery} />
                                            <span className="font-mono text-[11.5px] text-ink-muted tabular-nums">
                                                {col.entryCount} entries
                                            </span>
                                        </div>
                                    </CommandItem>
                                ))}
                            </CommandGroup>
                        )}

                        {blueprints.length > 0 && (
                            <CommandGroup heading="Blueprints">
                                {blueprints.map((bp) => (
                                    <CommandItem
                                        key={`blueprint-${bp.key}`}
                                        value={`blueprint-${bp.key}`}
                                        onSelect={() =>
                                            navigateTo({
                                                id: bp.key,
                                                title: bp.title,
                                                subtitle: bp.key,
                                                url: bp.url,
                                                kind: 'blueprint',
                                            })
                                        }
                                    >
                                        <span className="grid h-6 w-6 shrink-0 place-items-center rounded-sm border border-border bg-surface text-ink-secondary">
                                            <LayoutTemplate
                                                className="h-3.5 w-3.5"
                                                strokeWidth={1.75}
                                                aria-hidden="true"
                                            />
                                        </span>
                                        <div className="flex min-w-0 flex-1 items-center gap-2 whitespace-nowrap">
                                            <HighlightedText text={bp.title} query={trimmedQuery} />
                                            <span className="truncate font-mono text-[11.5px] text-ink-muted">
                                                {bp.key}
                                            </span>
                                        </div>
                                    </CommandItem>
                                ))}
                            </CommandGroup>
                        )}

                        {assets.length > 0 && (
                            <CommandGroup heading="Assets">
                                {assets.map((asset) => (
                                    <CommandItem
                                        key={`asset-${asset.path}`}
                                        value={`asset-${asset.path}`}
                                        onSelect={() =>
                                            navigateTo({
                                                id: asset.path,
                                                title: asset.filename,
                                                subtitle: asset.dimensions ?? undefined,
                                                url: asset.url,
                                                kind: 'asset',
                                            })
                                        }
                                    >
                                        <AssetThumb src={asset.thumbUrl} />
                                        <div className="flex min-w-0 flex-1 items-center gap-2 whitespace-nowrap">
                                            <HighlightedText
                                                text={asset.filename}
                                                query={trimmedQuery}
                                            />
                                            {(asset.dimensions || asset.sizeLabel) && (
                                                <span className="truncate font-mono text-[11.5px] text-ink-muted tabular-nums">
                                                    {[asset.dimensions, asset.sizeLabel]
                                                        .filter(Boolean)
                                                        .join(' · ')}
                                                </span>
                                            )}
                                        </div>
                                    </CommandItem>
                                ))}
                            </CommandGroup>
                        )}

                        {actions.length > 0 && (
                            <CommandGroup heading="Actions">
                                {actions.map((action) => (
                                    <CommandItem
                                        key={`action-${action.id}`}
                                        value={`action-${action.id}`}
                                        onSelect={() =>
                                            navigateTo({
                                                id: action.id,
                                                title: action.title,
                                                subtitle: action.subtitle ?? undefined,
                                                url: action.url,
                                                kind: 'action',
                                            })
                                        }
                                    >
                                        <span className="grid h-6 w-6 shrink-0 place-items-center rounded-sm border border-border bg-surface text-ink-secondary">
                                            <ActionIcon icon={action.icon} />
                                        </span>
                                        <div className="flex min-w-0 flex-1 items-center gap-2 whitespace-nowrap">
                                            <HighlightedText
                                                text={action.title}
                                                query={trimmedQuery}
                                            />
                                        </div>
                                        {action.shortcut && (
                                            <div className="flex items-center gap-1">
                                                <Kbd>{action.shortcut}</Kbd>
                                            </div>
                                        )}
                                    </CommandItem>
                                ))}
                            </CommandGroup>
                        )}
                    </CommandList>

                    <div
                        className={cn(
                            'flex h-10 flex-wrap items-center gap-3.5 border-t border-border bg-canvas px-4 text-xs text-ink-muted',
                        )}
                    >
                        <span className="inline-flex items-center gap-1.5">
                            <Kbd>↑</Kbd>
                            <Kbd>↓</Kbd>
                            navigate
                        </span>
                        <span className="text-border-strong" aria-hidden="true">
                            ·
                        </span>
                        <span className="inline-flex items-center gap-1.5">
                            <Kbd>↵</Kbd>
                            open
                        </span>
                        <span className="text-border-strong" aria-hidden="true">
                            ·
                        </span>
                        <span className="inline-flex items-center gap-1.5">
                            <Kbd>⌘↵</Kbd>
                            open in slideout
                        </span>
                        <span className="text-border-strong" aria-hidden="true">
                            ·
                        </span>
                        <span className="inline-flex items-center gap-1.5">
                            <Kbd>esc</Kbd>
                            close
                        </span>
                    </div>
                </Command>
            </div>
        </div>
    );
}
