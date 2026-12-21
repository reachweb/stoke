import * as React from 'react';
import type { Editor } from '@tiptap/core';
import { NodeSelection } from '@tiptap/pm/state';
import { useEditorState } from '@tiptap/react';
import { BubbleMenu } from '@tiptap/react/menus';
import {
    AlertCircle,
    Bold,
    ChevronDown,
    Code,
    FileText,
    Globe,
    Heading,
    Italic,
    Link2,
    Search,
    Underline,
    Unlink,
} from 'lucide-react';
import {
    useStudioFloatingZIndex,
    useStudioPortalContainer,
} from '@/components/studio/StudioPortalContext';
import { Button } from '@/components/ui/button';
import { Kbd } from '@/components/ui/kbd';
import { isSafeLinkHref } from '@/lib/aesopCodec';
import { resolveCpPrefixFromDom } from '@/lib/csrf';
import { cn } from '@/lib/utils';
import type { ElementSummary } from '@/types/blueprint';

export interface BubbleToolbarProps {
    editor: Editor | null;
    site?: string;
    disabled?: boolean;
    onLinkPopoverOpenChange?: (open: boolean) => void;
}

const HEADING_OPTIONS: ReadonlyArray<{ label: string; short: string; level: 0 | 2 | 3 | 4 }> = [
    { label: 'Paragraph', short: 'Text', level: 0 },
    { label: 'Heading 2', short: 'H2', level: 2 },
    { label: 'Heading 3', short: 'H3', level: 3 },
    { label: 'Heading 4', short: 'H4', level: 4 },
];

/**
 * Floating text selection formatting toolbar + Link popover (`T4.8`, Paraframe `frame:5tkgplaq8s`):
 * - Uses TipTap v3 `BubbleMenu` (`@tiptap/react/menus`) + `useEditorState` so parent form never
 *   re-renders on cursor moves (`shouldRerenderOnTransaction: false`).
 * - Mounts inside `useStudioPortalContainer()` with `data-stoke-floating-overlay=""` so it
 *   functions cleanly inside stacked `SlideoutDrawer` portals (`R4.1 §2.2`).
 * - Enforces `isSafeLinkHref` XSS protocol allowlist on every applied link.
 */
export function BubbleToolbar({
    editor,
    site = 'default',
    disabled = false,
    onLinkPopoverOpenChange,
}: BubbleToolbarProps) {
    const portalContainer = useStudioPortalContainer();
    const floatingZIndex = useStudioFloatingZIndex();

    const [linkOpen, setLinkOpen] = React.useState(false);
    const [linkMode, setLinkMode] = React.useState<'url' | 'entry'>('url');
    const [urlValue, setUrlValue] = React.useState('');
    const [urlError, setUrlError] = React.useState<string | null>(null);
    const [headingMenuOpen, setHeadingMenuOpen] = React.useState(false);
    const [entryQuery, setEntryQuery] = React.useState('');
    const [entryResults, setEntryResults] = React.useState<ElementSummary[]>([]);
    const [searchingEntries, setSearchingEntries] = React.useState(false);

    const linkOpenRef = React.useRef(false);
    const urlInputRef = React.useRef<HTMLInputElement | null>(null);
    const entryInputRef = React.useRef<HTMLInputElement | null>(null);

    const updateLinkOpen = React.useCallback(
        (next: boolean) => {
            linkOpenRef.current = next;
            setLinkOpen(next);
            onLinkPopoverOpenChange?.(next);
            if (!next) {
                setUrlError(null);
            }
        },
        [onLinkPopoverOpenChange],
    );

    const state = useEditorState({
        editor,
        selector: (ctx) => {
            const ed = ctx.editor;
            if (!ed) {
                return {
                    bold: false,
                    italic: false,
                    underline: false,
                    code: false,
                    link: false,
                    linkHref: '',
                    headingLevel: 0 as 0 | 2 | 3 | 4,
                };
            }
            const headingLevel: 0 | 2 | 3 | 4 = ed.isActive('heading', { level: 2 })
                ? 2
                : ed.isActive('heading', { level: 3 })
                  ? 3
                  : ed.isActive('heading', { level: 4 })
                    ? 4
                    : 0;
            const linkAttrs = ed.getAttributes('link') as { href?: unknown };
            return {
                bold: ed.isActive('bold'),
                italic: ed.isActive('italic'),
                underline: ed.isActive('underline'),
                code: ed.isActive('code'),
                link: ed.isActive('link'),
                linkHref: typeof linkAttrs.href === 'string' ? linkAttrs.href : '',
                headingLevel,
            };
        },
    });

    // Search internal entries when Link popover switches to "Internal entry" mode (`frame:5tkgplaq8s`).
    React.useEffect(() => {
        if (!linkOpen || linkMode !== 'entry') return;
        const controller = new AbortController();
        const params = new URLSearchParams();
        if (entryQuery.trim()) params.set('q', entryQuery.trim());
        if (site) params.set('site', site);

        setSearchingEntries(true);
        const cpPrefix = resolveCpPrefixFromDom();
        fetch(`${cpPrefix}/api/relations/entries?${params.toString()}`, {
            credentials: 'same-origin',
            headers: { Accept: 'application/json' },
            signal: controller.signal,
        })
            .then((r) => (r.ok ? r.json() : { items: [] }))
            .then((data: { items?: ElementSummary[] }) => {
                setEntryResults(data.items ?? []);
            })
            .catch(() => {})
            .finally(() => {
                setSearchingEntries(false);
            });

        return () => controller.abort();
    }, [entryQuery, linkMode, linkOpen, site]);

    const openLinkPopover = React.useCallback(() => {
        if (!editor || disabled) return;
        setHeadingMenuOpen(false);
        const existingHref = state?.linkHref ?? '';
        setUrlValue(existingHref);
        setUrlError(null);
        setLinkMode('url');
        updateLinkOpen(true);
        requestAnimationFrame(() => {
            urlInputRef.current?.focus();
            urlInputRef.current?.select();
        });
    }, [disabled, editor, state?.linkHref, updateLinkOpen]);

    const closeLinkPopover = React.useCallback(
        (refocusEditor = true) => {
            updateLinkOpen(false);
            if (refocusEditor && editor && !editor.isDestroyed) {
                editor.commands.focus();
            }
        },
        [editor, updateLinkOpen],
    );

    const applyLinkHref = React.useCallback(
        (rawHref: string) => {
            if (!editor || disabled) return;
            const trimmed = rawHref.trim();
            if (!trimmed) {
                editor.chain().focus().extendMarkRange('link').unsetLink().run();
                closeLinkPopover(false);
                return;
            }
            if (!isSafeLinkHref(trimmed)) {
                setUrlError(
                    'Enter a valid https://, http://, mailto:, tel:, or relative /path URL.',
                );
                return;
            }
            editor
                .chain()
                .focus()
                .extendMarkRange('link')
                .setLink({
                    href: trimmed,
                    target: trimmed.startsWith('http://') || trimmed.startsWith('https://')
                        ? '_blank'
                        : null,
                })
                .run();
            closeLinkPopover(false);
        },
        [closeLinkPopover, disabled, editor],
    );

    const handleLinkKeyDown = (event: React.KeyboardEvent) => {
        if (event.key === 'Escape') {
            // Tier 2 of 4-tier Escape chain (`R4.1 §2.2 Rule 4`): close only link popover.
            event.preventDefault();
            event.stopPropagation();
            closeLinkPopover(true);
        } else if (event.key === 'Enter' && linkMode === 'url') {
            event.preventDefault();
            event.stopPropagation();
            applyLinkHref(urlValue);
        }
    };

    React.useEffect(() => {
        if (!linkOpen) return;
        requestAnimationFrame(() => {
            window.dispatchEvent(new Event('resize'));
        });
    }, [linkOpen]);

    // Capture-phase Tier 2 Escape handler (`R4.1 §2.2 Rule 4`):
    // bound on `window` with `stopImmediatePropagation()` so Escape closes ONLY the Link Popover
    // or Heading Menu before Radix Dialog's `document` DismissableLayer listener ever sees it.
    React.useEffect(() => {
        if (!linkOpen && !headingMenuOpen) return;
        const onKeyDown = (event: KeyboardEvent) => {
            if (event.key !== 'Escape') return;
            event.preventDefault();
            event.stopPropagation();
            event.stopImmediatePropagation();
            if (linkOpen) {
                closeLinkPopover(true);
            } else if (headingMenuOpen) {
                setHeadingMenuOpen(false);
            }
        };
        window.addEventListener('keydown', onKeyDown, true);
        return () => window.removeEventListener('keydown', onKeyDown, true);
    }, [closeLinkPopover, headingMenuOpen, linkOpen]);

    if (!editor || disabled) {
        return null;
    }

    const activeHeadingLabel =
        HEADING_OPTIONS.find((h) => h.level === (state?.headingLevel ?? 0))?.short ?? 'Text';

    return (
        <BubbleMenu
            editor={editor}
            pluginKey="stokeBubbleToolbar"
            appendTo={() => portalContainer ?? document.body}
            updateDelay={60}
            shouldShow={({ editor: ed, state: edState }) => {
                if (!ed.isEditable) return false;
                if (linkOpenRef.current) return true;
                if (edState.selection.empty) return false;
                if (edState.selection instanceof NodeSelection) return false;
                if (ed.isActive('codeBlock')) return false;
                return true;
            }}
            options={{
                strategy: 'fixed',
                placement: 'top',
                offset: 8,
                flip: { padding: 8 },
                shift: { padding: 8 },
                onHide: () => {
                    setHeadingMenuOpen(false);
                    if (linkOpenRef.current) {
                        updateLinkOpen(false);
                    }
                },
            }}
            data-stoke-floating-overlay=""
            data-testid="aesop-bubble-toolbar"
            style={{ zIndex: floatingZIndex }}
            className="flex flex-col items-start gap-1.5"
        >
            {/* Primary Formatting Toolbar (`frame:5tkgplaq8s`) */}
            <div
                role="toolbar"
                aria-label="Text formatting"
                className="inline-flex items-center gap-0.5 rounded-md border border-border bg-elevated p-1 text-ink shadow-md"
            >
                <button
                    type="button"
                    aria-label="Bold"
                    aria-pressed={Boolean(state?.bold)}
                    title="Bold (⌘B)"
                    onMouseDown={(e) => e.preventDefault()}
                    onClick={() => editor.chain().focus().toggleBold().run()}
                    className={cn(
                        'inline-flex h-7 w-7 items-center justify-center rounded-sm transition-colors cursor-pointer',
                        state?.bold
                            ? 'bg-accent-soft text-signal-strong'
                            : 'text-ink-secondary hover:bg-subtle hover:text-ink',
                    )}
                >
                    <Bold className="h-3.5 w-3.5" strokeWidth={2.25} aria-hidden="true" />
                </button>

                <button
                    type="button"
                    aria-label="Italic"
                    aria-pressed={Boolean(state?.italic)}
                    title="Italic (⌘I)"
                    onMouseDown={(e) => e.preventDefault()}
                    onClick={() => editor.chain().focus().toggleItalic().run()}
                    className={cn(
                        'inline-flex h-7 w-7 items-center justify-center rounded-sm transition-colors cursor-pointer',
                        state?.italic
                            ? 'bg-accent-soft text-signal-strong'
                            : 'text-ink-secondary hover:bg-subtle hover:text-ink',
                    )}
                >
                    <Italic className="h-3.5 w-3.5" strokeWidth={2} aria-hidden="true" />
                </button>

                <button
                    type="button"
                    aria-label="Underline"
                    aria-pressed={Boolean(state?.underline)}
                    title="Underline (⌘U)"
                    onMouseDown={(e) => e.preventDefault()}
                    onClick={() => editor.chain().focus().toggleUnderline().run()}
                    className={cn(
                        'inline-flex h-7 w-7 items-center justify-center rounded-sm transition-colors cursor-pointer',
                        state?.underline
                            ? 'bg-accent-soft text-signal-strong'
                            : 'text-ink-secondary hover:bg-subtle hover:text-ink',
                    )}
                >
                    <Underline className="h-3.5 w-3.5" strokeWidth={2} aria-hidden="true" />
                </button>

                <button
                    type="button"
                    aria-label="Inline code"
                    aria-pressed={Boolean(state?.code)}
                    title="Inline code (⌘E)"
                    onMouseDown={(e) => e.preventDefault()}
                    onClick={() => editor.chain().focus().toggleCode().run()}
                    className={cn(
                        'inline-flex h-7 w-7 items-center justify-center rounded-sm transition-colors cursor-pointer',
                        state?.code
                            ? 'bg-accent-soft text-signal-strong'
                            : 'text-ink-secondary hover:bg-subtle hover:text-ink',
                    )}
                >
                    <Code className="h-3.5 w-3.5" strokeWidth={2} aria-hidden="true" />
                </button>

                <button
                    type="button"
                    aria-label="Link"
                    aria-pressed={Boolean(state?.link || linkOpen)}
                    aria-expanded={linkOpen}
                    title="Add or edit link"
                    onMouseDown={(e) => e.preventDefault()}
                    onClick={() => {
                        if (linkOpen) {
                            closeLinkPopover(true);
                        } else {
                            openLinkPopover();
                        }
                    }}
                    className={cn(
                        'inline-flex h-7 w-7 items-center justify-center rounded-sm transition-colors cursor-pointer',
                        state?.link || linkOpen
                            ? 'bg-accent-soft text-signal-strong'
                            : 'text-ink-secondary hover:bg-subtle hover:text-ink',
                    )}
                >
                    <Link2 className="h-3.5 w-3.5" strokeWidth={2} aria-hidden="true" />
                </button>

                <span className="mx-1 h-4 w-px bg-border" aria-hidden="true" />

                {/* Heading Level Selector (`frame:5tkgplaq8s`) */}
                <div className="relative">
                    <button
                        type="button"
                        aria-label="Heading level"
                        aria-expanded={headingMenuOpen}
                        onMouseDown={(e) => e.preventDefault()}
                        onClick={() => {
                            if (linkOpen) updateLinkOpen(false);
                            setHeadingMenuOpen((prev) => !prev);
                        }}
                        className={cn(
                            'inline-flex h-7 items-center gap-1 rounded-sm px-2 text-xs font-medium transition-colors cursor-pointer',
                            state?.headingLevel
                                ? 'bg-accent-soft text-ink'
                                : 'text-ink-secondary hover:bg-subtle hover:text-ink',
                        )}
                    >
                        <Heading
                            className={cn('h-3.5 w-3.5', state?.headingLevel && 'text-signal-strong')}
                            strokeWidth={1.75}
                            aria-hidden="true"
                        />
                        <span>{activeHeadingLabel}</span>
                        <ChevronDown className="h-3 w-3 text-ink-muted" aria-hidden="true" />
                    </button>

                    {headingMenuOpen && (
                        <div
                            role="menu"
                            aria-label="Choose heading level"
                            data-stoke-floating-overlay=""
                            className="absolute left-0 top-full mt-1 w-36 rounded-md border border-border bg-elevated p-1 shadow-md"
                        >
                            {HEADING_OPTIONS.map((opt) => {
                                const active = (state?.headingLevel ?? 0) === opt.level;
                                return (
                                    <button
                                        key={opt.short}
                                        type="button"
                                        role="menuitemradio"
                                        aria-checked={active}
                                        onMouseDown={(e) => e.preventDefault()}
                                        onClick={() => {
                                            if (opt.level === 0) {
                                                editor.chain().focus().setParagraph().run();
                                            } else {
                                                editor
                                                    .chain()
                                                    .focus()
                                                    .toggleHeading({ level: opt.level })
                                                    .run();
                                            }
                                            setHeadingMenuOpen(false);
                                        }}
                                        className={cn(
                                            'flex w-full items-center justify-between rounded-sm px-2 py-1.5 text-left text-xs transition-colors cursor-pointer',
                                            active
                                                ? 'bg-accent-soft font-medium text-ink'
                                                : 'text-ink hover:bg-subtle',
                                        )}
                                    >
                                        <span>{opt.label}</span>
                                        <span className="font-mono text-[10px] text-ink-muted">
                                            {opt.short}
                                        </span>
                                    </button>
                                );
                            })}
                        </div>
                    )}
                </div>
            </div>

            {/* Inline Link Popover below Toolbar (`frame:5tkgplaq8s`) */}
            {linkOpen && (
                <div
                    role="dialog"
                    aria-label="Edit link"
                    data-stoke-floating-overlay=""
                    data-testid="aesop-link-popover"
                    onKeyDown={handleLinkKeyDown}
                    className="w-[380px] max-w-[calc(100vw-2rem)] rounded-lg border border-border bg-elevated p-2.5 text-ink shadow-md"
                >
                    {linkMode === 'url' ? (
                        <div className="space-y-1.5">
                            <div className="flex items-center gap-2">
                                <div className="relative flex-1">
                                    <Link2
                                        className="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-ink-muted"
                                        aria-hidden="true"
                                    />
                                    <input
                                        ref={urlInputRef}
                                        type="text"
                                        aria-label="Link URL"
                                        value={urlValue}
                                        onChange={(e) => {
                                            setUrlValue(e.target.value);
                                            if (urlError) setUrlError(null);
                                        }}
                                        placeholder="https://fieldnotes.dev/docs/…"
                                        aria-invalid={Boolean(urlError)}
                                        className={cn(
                                            'h-9 w-full rounded-sm border bg-surface pl-8 pr-2.5 font-mono text-xs text-ink placeholder:text-ink-muted focus:outline-none',
                                            urlError
                                                ? 'border-danger ring-2 ring-danger/20'
                                                : 'border-border-focus ring-2 ring-border-focus/15',
                                        )}
                                    />
                                </div>

                                {state?.link && (
                                    <button
                                        type="button"
                                        aria-label="Remove link"
                                        title="Remove link"
                                        onClick={() => applyLinkHref('')}
                                        className="inline-flex h-9 w-9 shrink-0 items-center justify-center rounded-sm border border-border bg-surface text-ink-muted transition-colors hover:bg-danger-soft hover:text-danger cursor-pointer"
                                    >
                                        <Unlink className="h-3.5 w-3.5" aria-hidden="true" />
                                    </button>
                                )}

                                <Button
                                    type="button"
                                    size="sm"
                                    className="h-9 shrink-0 px-3.5"
                                    onClick={() => applyLinkHref(urlValue)}
                                >
                                    Apply
                                </Button>
                            </div>

                            {urlError && (
                                <p
                                    role="alert"
                                    className="flex items-center gap-1.5 text-[11px] font-medium text-danger"
                                >
                                    <AlertCircle className="h-3 w-3 shrink-0" aria-hidden="true" />
                                    <span>{urlError}</span>
                                </p>
                            )}
                        </div>
                    ) : (
                        <div className="space-y-2">
                            <div className="relative">
                                <Search
                                    className="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-ink-muted"
                                    aria-hidden="true"
                                />
                                <input
                                    ref={entryInputRef}
                                    type="search"
                                    aria-label="Search internal entries"
                                    value={entryQuery}
                                    onChange={(e) => setEntryQuery(e.target.value)}
                                    placeholder="Search entries by title or slug…"
                                    className="h-9 w-full rounded-sm border border-border-strong bg-surface pl-8 pr-2.5 text-xs text-ink placeholder:text-ink-muted focus:border-border-focus focus:outline-none"
                                />
                            </div>
                            <div className="max-h-40 space-y-0.5 overflow-y-auto">
                                {searchingEntries ? (
                                    <div className="py-3 text-center text-xs text-ink-muted">
                                        Searching…
                                    </div>
                                ) : entryResults.length === 0 ? (
                                    <div className="py-3 text-center text-xs text-ink-muted">
                                        No matching entries found.
                                    </div>
                                ) : (
                                    entryResults.map((entry) => {
                                        const href = entry.uri || `/${entry.slug}`;
                                        return (
                                            <button
                                                key={entry.id}
                                                type="button"
                                                onClick={() => applyLinkHref(href)}
                                                className="flex w-full items-center justify-between gap-2 rounded-sm px-2 py-1.5 text-left text-xs transition-colors hover:bg-subtle cursor-pointer"
                                            >
                                                <span className="flex min-w-0 items-center gap-1.5 font-medium text-ink">
                                                    <FileText
                                                        className="h-3.5 w-3.5 shrink-0 text-ink-muted"
                                                        aria-hidden="true"
                                                    />
                                                    <span className="truncate">{entry.title}</span>
                                                </span>
                                                <span className="shrink-0 font-mono text-[11px] text-ink-muted">
                                                    {href}
                                                </span>
                                            </button>
                                        );
                                    })
                                )}
                            </div>
                        </div>
                    )}

                    {/* Bottom Segmented Mode Switch + Keyboard Hints (`frame:5tkgplaq8s`) */}
                    <div className="mt-2.5 flex items-center justify-between gap-2 border-t border-border-row pt-2">
                        <div
                            role="group"
                            aria-label="Link target mode"
                            className="inline-flex rounded-sm border border-border bg-subtle p-0.5"
                        >
                            <button
                                type="button"
                                aria-pressed={linkMode === 'url'}
                                onClick={() => {
                                    setLinkMode('url');
                                    requestAnimationFrame(() => urlInputRef.current?.focus());
                                }}
                                className={cn(
                                    'inline-flex h-6 items-center gap-1 rounded-[4px] px-2 text-[11px] font-medium transition-colors cursor-pointer',
                                    linkMode === 'url'
                                        ? 'bg-surface text-ink shadow-sm'
                                        : 'text-ink-muted hover:text-ink',
                                )}
                            >
                                <Globe className="h-3 w-3" aria-hidden="true" />
                                <span>URL</span>
                            </button>
                            <button
                                type="button"
                                aria-pressed={linkMode === 'entry'}
                                onClick={() => {
                                    setLinkMode('entry');
                                    requestAnimationFrame(() => entryInputRef.current?.focus());
                                }}
                                className={cn(
                                    'inline-flex h-6 items-center gap-1 rounded-[4px] px-2 text-[11px] font-medium transition-colors cursor-pointer',
                                    linkMode === 'entry'
                                        ? 'bg-surface text-ink shadow-sm'
                                        : 'text-ink-muted hover:text-ink',
                                )}
                            >
                                <Search className="h-3 w-3" aria-hidden="true" />
                                <span>Internal entry</span>
                            </button>
                        </div>

                        <div className="flex items-center gap-2 text-[11px] text-ink-muted">
                            <span className="inline-flex items-center gap-1">
                                <Kbd>↵</Kbd>
                                <span>apply</span>
                            </span>
                            <span className="inline-flex items-center gap-1">
                                <Kbd>esc</Kbd>
                                <span>close</span>
                            </span>
                        </div>
                    </div>
                </div>
            )}
        </BubbleMenu>
    );
}
