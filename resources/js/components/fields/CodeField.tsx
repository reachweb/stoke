import * as React from 'react';
import { Code2 } from 'lucide-react';
import { FieldWrapper } from '@/components/fields/FieldWrapper';
import type { FieldComponentProps } from '@/components/fields/types';
import { cn } from '@/lib/utils';

const CODE_LANGUAGES = [
    'plain',
    'rust',
    'typescript',
    'javascript',
    'html',
    'css',
    'yaml',
    'json',
    'sql',
    'bash',
    'markdown',
] as const;

/**
 * `code` fieldtype component (`T4.7`): monospace code editor with language selector,
 * line-number gutter (`tabular-nums`), and `Tab` / `Shift+Tab` 2-space indentation.
 */
export function CodeField({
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
    const defaultLang =
        typeof field.config?.language === 'string' && field.config.language.trim()
            ? field.config.language.trim().toLowerCase()
            : 'plain';
    const [language, setLanguage] = React.useState(defaultLang);
    const textareaRef = React.useRef<HTMLTextAreaElement | null>(null);

    const lineCount = Math.max(4, strVal.split('\n').length);

    const handleKeyDown = (event: React.KeyboardEvent<HTMLTextAreaElement>) => {
        if (event.key !== 'Tab' || disabled) return;
        event.preventDefault();
        const el = event.currentTarget;
        const start = el.selectionStart;
        const end = el.selectionEnd;

        if (event.shiftKey) {
            const lineStart = strVal.lastIndexOf('\n', start - 1) + 1;
            const before = strVal.slice(0, lineStart);
            const lineRest = strVal.slice(lineStart);
            if (lineRest.startsWith('  ')) {
                const next = `${before}${lineRest.slice(2)}`;
                onChange(next);
                requestAnimationFrame(() => {
                    el.setSelectionRange(Math.max(lineStart, start - 2), Math.max(lineStart, end - 2));
                });
            }
            return;
        }

        const next = `${strVal.slice(0, start)}  ${strVal.slice(end)}`;
        onChange(next);
        requestAnimationFrame(() => {
            el.setSelectionRange(start + 2, start + 2);
        });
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
                <div className="flex items-center justify-between border-b border-border bg-canvas px-3 py-1.5">
                    <span className="inline-flex items-center gap-1.5 font-mono text-[11px] text-ink-muted">
                        <Code2 className="h-3.5 w-3.5" aria-hidden="true" />
                        <span>{lineCount} lines</span>
                    </span>
                    <select
                        aria-label={`${field.display} language`}
                        value={language}
                        disabled={disabled}
                        onChange={(e) => setLanguage(e.target.value)}
                        className="h-6 rounded-sm border border-border bg-surface px-1.5 font-mono text-[11px] text-ink-secondary focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-border-focus"
                    >
                        {CODE_LANGUAGES.map((lang) => (
                            <option key={lang} value={lang}>
                                {lang}
                            </option>
                        ))}
                    </select>
                </div>

                <div className="flex">
                    <div
                        aria-hidden="true"
                        className="select-none border-r border-border-row bg-canvas px-2.5 py-2.5 text-right font-mono text-[12px] leading-[1.6] text-ink-muted tabular-nums"
                    >
                        {Array.from({ length: lineCount }, (_, idx) => (
                            <div key={idx}>{idx + 1}</div>
                        ))}
                    </div>
                    <textarea
                        ref={textareaRef}
                        id={id}
                        name={name}
                        rows={Math.min(18, lineCount)}
                        value={strVal}
                        onChange={(e) => onChange(e.target.value)}
                        onBlur={onBlur}
                        onKeyDown={handleKeyDown}
                        disabled={disabled}
                        spellCheck={false}
                        autoCapitalize="off"
                        autoCorrect="off"
                        aria-invalid={Boolean(error)}
                        className="min-h-[112px] w-full resize-y bg-surface px-3 py-2.5 font-mono text-[13px] leading-[1.6] text-ink placeholder:text-ink-muted focus:outline-none disabled:opacity-50"
                    />
                </div>
            </div>
        </FieldWrapper>
    );
}
