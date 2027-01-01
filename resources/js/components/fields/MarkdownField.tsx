import * as React from 'react';
import {
    Bold,
    Code,
    Eye,
    Heading2,
    Italic,
    Link2,
    List,
    Pencil,
    Quote,
} from 'lucide-react';
import { FieldWrapper } from '@/components/fields/FieldWrapper';
import type { FieldComponentProps } from '@/components/fields/types';
import { cn } from '@/lib/utils';

type MarkdownMode = 'write' | 'preview';

function isSafeLinkHref(raw: string): boolean {
    const trimmed = raw.trim();
    if (!trimmed) return false;
    // Reject ASCII control characters and backslashes (browsers normalize `/\evil.com` to `//evil.com`).
    if (/[\u0000-\u001f\u007f]/.test(trimmed) || trimmed.includes('\\')) {
        return false;
    }
    if (trimmed.startsWith('/')) {
        return !trimmed.startsWith('//');
    }
    if (trimmed.startsWith('#')) return true;
    return /^(https?:\/\/|mailto:|tel:)/i.test(trimmed);
}

/**
 * Pure React JSX Markdown inline renderer (zero `dangerouslySetInnerHTML`, zero XSS surface).
 */
function renderInlineMarkdown(text: string): React.ReactNode[] {
    const nodes: React.ReactNode[] = [];
    const tokenRe =
        /(`[^`]+`|\*\*[^*]+\*\*|\*[^*]+\*|\[([^\]]+)\]\(([^)]+)\))/g;
    let lastIndex = 0;
    let match: RegExpExecArray | null;
    let key = 0;

    while ((match = tokenRe.exec(text)) !== null) {
        if (match.index > lastIndex) {
            nodes.push(text.slice(lastIndex, match.index));
        }
        const token = match[0];
        if (token.startsWith('`')) {
            nodes.push(
                <code
                    key={key++}
                    className="rounded-[4px] border border-border bg-subtle px-1 py-0.5 font-mono text-[12px] text-ink"
                >
                    {token.slice(1, -1)}
                </code>,
            );
        } else if (token.startsWith('**')) {
            nodes.push(
                <strong key={key++} className="font-semibold text-ink">
                    {token.slice(2, -2)}
                </strong>,
            );
        } else if (token.startsWith('*')) {
            nodes.push(
                <em key={key++} className="italic">
                    {token.slice(1, -1)}
                </em>,
            );
        } else if (match[2] && match[3]) {
            const href = match[3].trim();
            if (isSafeLinkHref(href)) {
                nodes.push(
                    <a
                        key={key++}
                        href={href}
                        target="_blank"
                        rel="noopener noreferrer"
                        className="font-medium text-ink underline decoration-signal-strong underline-offset-2 hover:decoration-signal"
                    >
                        {match[2]}
                    </a>,
                );
            } else {
                nodes.push(<span key={key++}>{match[2]}</span>);
            }
        }
        lastIndex = tokenRe.lastIndex;
    }

    if (lastIndex < text.length) {
        nodes.push(text.slice(lastIndex));
    }
    return nodes;
}

function renderMarkdownPreview(source: string): React.ReactNode {
    const lines = source.replace(/\r\n/g, '\n').split('\n');
    const blocks: React.ReactNode[] = [];
    let i = 0;
    let key = 0;

    while (i < lines.length) {
        const line = lines[i];
        if (!line.trim()) {
            i += 1;
            continue;
        }
        if (line.startsWith('```')) {
            const codeLines: string[] = [];
            i += 1;
            while (i < lines.length && !lines[i].startsWith('```')) {
                codeLines.push(lines[i]);
                i += 1;
            }
            i += 1;
            blocks.push(
                <pre
                    key={key++}
                    className="overflow-x-auto rounded-sm border border-border bg-subtle p-3 font-mono text-xs text-ink"
                >
                    <code>{codeLines.join('\n')}</code>
                </pre>,
            );
            continue;
        }
        const headingMatch = line.match(/^(#{1,4})\s+(.+)$/);
        if (headingMatch) {
            const level = headingMatch[1].length;
            const cls =
                level === 1
                    ? 'text-xl font-bold text-ink'
                    : level === 2
                      ? 'text-lg font-semibold text-ink'
                      : 'text-base font-semibold text-ink';
            blocks.push(
                <div key={key++} className={cls}>
                    {renderInlineMarkdown(headingMatch[2])}
                </div>,
            );
            i += 1;
            continue;
        }
        if (line.startsWith('> ')) {
            blocks.push(
                <blockquote
                    key={key++}
                    className="border-l-2 border-border-strong pl-3 italic text-ink-secondary"
                >
                    {renderInlineMarkdown(line.slice(2))}
                </blockquote>,
            );
            i += 1;
            continue;
        }
        if (/^[-*]\s+/.test(line)) {
            const items: string[] = [];
            while (i < lines.length && /^[-*]\s+/.test(lines[i])) {
                items.push(lines[i].replace(/^[-*]\s+/, ''));
                i += 1;
            }
            blocks.push(
                <ul key={key++} className="list-disc space-y-1 pl-5 text-sm text-ink-secondary">
                    {items.map((item, idx) => (
                        <li key={idx}>{renderInlineMarkdown(item)}</li>
                    ))}
                </ul>,
            );
            continue;
        }
        blocks.push(
            <p key={key++} className="text-sm leading-relaxed text-ink-secondary">
                {renderInlineMarkdown(line)}
            </p>,
        );
        i += 1;
    }

    if (blocks.length === 0) {
        return <p className="text-sm italic text-ink-muted">Nothing to preview yet.</p>;
    }
    return <div className="space-y-3">{blocks}</div>;
}

/**
 * `markdown` fieldtype component (`T4.7`): Write/Preview toggle, formatting toolbar,
 * `Cmd+B`/`Cmd+I`/`Cmd+K` shortcuts, and drag-and-drop image Markdown insertion.
 */
export function MarkdownField({
    field,
    name,
    id,
    value,
    onChange,
    onBlur,
    error,
    disabled,
}: FieldComponentProps<string | null | undefined>) {
    const strVal = typeof value === 'string' ? value : '';
    const [mode, setMode] = React.useState<MarkdownMode>('write');
    const textareaRef = React.useRef<HTMLTextAreaElement | null>(null);
    const placeholder =
        typeof field.config?.placeholder === 'string'
            ? field.config.placeholder
            : 'Write in Markdown…';

    const wrapSelection = React.useCallback(
        (before: string, after = '', fallbackText = 'text') => {
            const el = textareaRef.current;
            if (!el || disabled) return;
            const start = el.selectionStart ?? strVal.length;
            const end = el.selectionEnd ?? strVal.length;
            const selected = strVal.slice(start, end) || fallbackText;
            const next = `${strVal.slice(0, start)}${before}${selected}${after}${strVal.slice(end)}`;
            onChange(next);
            requestAnimationFrame(() => {
                el.focus();
                el.setSelectionRange(start + before.length, start + before.length + selected.length);
            });
        },
        [disabled, onChange, strVal],
    );

    const handleKeyDown = (event: React.KeyboardEvent<HTMLTextAreaElement>) => {
        if (!(event.metaKey || event.ctrlKey) || event.altKey) return;
        const key = event.key.toLowerCase();
        if (key === 'b') {
            event.preventDefault();
            wrapSelection('**', '**', 'bold');
        } else if (key === 'i') {
            event.preventDefault();
            wrapSelection('*', '*', 'italic');
        } else if (key === 'k') {
            event.preventDefault();
            wrapSelection('[', '](https://)', 'link text');
        }
    };

    const handleDrop = (event: React.DragEvent<HTMLTextAreaElement>) => {
        const file = event.dataTransfer.files?.[0];
        if (!file || !file.type.startsWith('image/') || disabled) return;
        event.preventDefault();
        const safeAlt = file.name.replace(/\.[^.]+$/, '').replace(/[-_]+/g, ' ');
        const safeName = file.name.replace(/[^a-zA-Z0-9._-]/g, '-');
        wrapSelection(`![${safeAlt}](/assets/${safeName})`, '', '');
    };

    return (
        <FieldWrapper
            id={id}
            name={name}
            label={field.display}
            handle={field.handle}
            fieldType={field.type}
            required={field.required}
            instructions={field.instructions}
            error={error}
        >
            <div
                className={cn(
                    'overflow-hidden rounded-sm border bg-surface transition-colors',
                    error
                        ? 'border-danger ring-3 ring-danger/15'
                        : 'border-border-strong focus-within:border-border-focus',
                )}
            >
                {/* Toolbar + Write/Preview Switcher */}
                <div className="flex flex-wrap items-center justify-between gap-2 border-b border-border bg-canvas px-2 py-1.5">
                    <div className="flex items-center gap-0.5" role="toolbar" aria-label="Markdown formatting">
                        <button
                            type="button"
                            disabled={disabled || mode === 'preview'}
                            onClick={() => wrapSelection('**', '**', 'bold')}
                            aria-label="Bold"
                            title="Bold (⌘B)"
                            className="inline-flex h-7 w-7 items-center justify-center rounded-sm text-ink-secondary hover:bg-subtle hover:text-ink disabled:opacity-40 cursor-pointer"
                        >
                            <Bold className="h-3.5 w-3.5" aria-hidden="true" />
                        </button>
                        <button
                            type="button"
                            disabled={disabled || mode === 'preview'}
                            onClick={() => wrapSelection('*', '*', 'italic')}
                            aria-label="Italic"
                            title="Italic (⌘I)"
                            className="inline-flex h-7 w-7 items-center justify-center rounded-sm text-ink-secondary hover:bg-subtle hover:text-ink disabled:opacity-40 cursor-pointer"
                        >
                            <Italic className="h-3.5 w-3.5" aria-hidden="true" />
                        </button>
                        <button
                            type="button"
                            disabled={disabled || mode === 'preview'}
                            onClick={() => wrapSelection('## ', '', 'Heading')}
                            aria-label="Heading"
                            title="Heading"
                            className="inline-flex h-7 w-7 items-center justify-center rounded-sm text-ink-secondary hover:bg-subtle hover:text-ink disabled:opacity-40 cursor-pointer"
                        >
                            <Heading2 className="h-3.5 w-3.5" aria-hidden="true" />
                        </button>
                        <button
                            type="button"
                            disabled={disabled || mode === 'preview'}
                            onClick={() => wrapSelection('`', '`', 'code')}
                            aria-label="Inline code"
                            title="Inline code"
                            className="inline-flex h-7 w-7 items-center justify-center rounded-sm text-ink-secondary hover:bg-subtle hover:text-ink disabled:opacity-40 cursor-pointer"
                        >
                            <Code className="h-3.5 w-3.5" aria-hidden="true" />
                        </button>
                        <button
                            type="button"
                            disabled={disabled || mode === 'preview'}
                            onClick={() => wrapSelection('[', '](https://)', 'link text')}
                            aria-label="Link"
                            title="Insert link (⌘K)"
                            className="inline-flex h-7 w-7 items-center justify-center rounded-sm text-ink-secondary hover:bg-subtle hover:text-ink disabled:opacity-40 cursor-pointer"
                        >
                            <Link2 className="h-3.5 w-3.5" aria-hidden="true" />
                        </button>
                        <button
                            type="button"
                            disabled={disabled || mode === 'preview'}
                            onClick={() => wrapSelection('- ', '', 'List item')}
                            aria-label="Bullet list"
                            title="Bullet list"
                            className="inline-flex h-7 w-7 items-center justify-center rounded-sm text-ink-secondary hover:bg-subtle hover:text-ink disabled:opacity-40 cursor-pointer"
                        >
                            <List className="h-3.5 w-3.5" aria-hidden="true" />
                        </button>
                        <button
                            type="button"
                            disabled={disabled || mode === 'preview'}
                            onClick={() => wrapSelection('> ', '', 'Quote')}
                            aria-label="Blockquote"
                            title="Blockquote"
                            className="inline-flex h-7 w-7 items-center justify-center rounded-sm text-ink-secondary hover:bg-subtle hover:text-ink disabled:opacity-40 cursor-pointer"
                        >
                            <Quote className="h-3.5 w-3.5" aria-hidden="true" />
                        </button>
                    </div>

                    <div
                        role="group"
                        aria-label="Markdown view mode"
                        className="inline-flex rounded-sm border border-border bg-subtle p-0.5 text-xs"
                    >
                        <button
                            type="button"
                            onClick={() => setMode('write')}
                            aria-pressed={mode === 'write'}
                            className={cn(
                                'inline-flex items-center gap-1 rounded-[4px] px-2 py-0.5 font-medium transition-colors cursor-pointer',
                                mode === 'write'
                                    ? 'bg-surface text-ink shadow-sm'
                                    : 'text-ink-muted hover:text-ink',
                            )}
                        >
                            <Pencil className="h-3 w-3" aria-hidden="true" />
                            <span>Write</span>
                        </button>
                        <button
                            type="button"
                            onClick={() => setMode('preview')}
                            aria-pressed={mode === 'preview'}
                            className={cn(
                                'inline-flex items-center gap-1 rounded-[4px] px-2 py-0.5 font-medium transition-colors cursor-pointer',
                                mode === 'preview'
                                    ? 'bg-surface text-ink shadow-sm'
                                    : 'text-ink-muted hover:text-ink',
                            )}
                        >
                            <Eye className="h-3 w-3" aria-hidden="true" />
                            <span>Preview</span>
                        </button>
                    </div>
                </div>

                {mode === 'write' ? (
                    <textarea
                        ref={textareaRef}
                        id={id}
                        name={name}
                        rows={7}
                        value={strVal}
                        onChange={(e) => onChange(e.target.value)}
                        onBlur={onBlur}
                        onKeyDown={handleKeyDown}
                        onDrop={handleDrop}
                        placeholder={placeholder}
                        disabled={disabled}
                        aria-invalid={Boolean(error)}
                        className="block min-h-[160px] w-full resize-y bg-surface px-3 py-2.5 font-mono text-[13px] leading-relaxed text-ink placeholder:text-ink-muted focus:outline-none disabled:opacity-50"
                    />
                ) : (
                    <div
                        id={id}
                        className="min-h-[160px] bg-surface px-4 py-3"
                        aria-label={`${field.display} preview`}
                    >
                        {renderMarkdownPreview(strVal)}
                    </div>
                )}
            </div>
        </FieldWrapper>
    );
}
