import * as React from 'react';
import { Link2, Lock, Unlock } from 'lucide-react';
import { FieldWrapper } from '@/components/fields/FieldWrapper';
import type { FieldComponentProps } from '@/components/fields/types';
import { Input } from '@/components/ui/input';
import { cn } from '@/lib/utils';

export function slugifyText(raw: string): string {
    return raw
        .normalize('NFKD')
        .replace(/[\u0300-\u036f]/g, '')
        .toLowerCase()
        .replace(/[^a-z0-9]+/g, '-')
        .replace(/^-+|-+$/g, '')
        .replace(/-{2,}/g, '-');
}

function renderRoutePreview(routePattern: string | null | undefined, slug: string): {
    prefix: string;
    slugPart: string;
} {
    const cleanSlug = slug.trim() || 'your-slug';
    if (!routePattern) {
        return { prefix: '/', slugPart: cleanSlug };
    }
    const year = String(new Date().getUTCFullYear());
    const replaced = routePattern
        .replace('{year}', year)
        .replace('{parent_uri}/', '')
        .replace('{parent_uri}', '');
    const idx = replaced.indexOf('{slug}');
    if (idx === -1) {
        const base = replaced.endsWith('/') ? replaced : `${replaced}/`;
        return { prefix: base, slugPart: cleanSlug };
    }
    return {
        prefix: replaced.slice(0, idx),
        slugPart: cleanSlug,
    };
}

export interface SlugFieldProps extends FieldComponentProps<string | null | undefined> {
    /** Optional explicit lock state (e.g. locked by default on existing published entries). */
    initialLocked?: boolean;
    /** Optional right-side label hint such as `"Locked after review"` (`frame:av7yt46j02`). */
    lockedHint?: string;
}

/**
 * `slug` fieldtype component (`T4.7`): monospace slug input auto-synced from `config.from`
 * (default `'title'`) until manually edited or locked, with live URI route preview
 * (matching `frame:dgj56fw6qs` & `frame:av7yt46j02`).
 */
export function SlugField({
    field,
    name,
    id,
    value,
    onChange,
    onBlur,
    error,
    disabled,
    rootData,
    context,
    initialLocked,
    lockedHint,
}: SlugFieldProps) {
    const strVal = typeof value === 'string' ? value : '';
    const sourceHandle =
        typeof field.config?.from === 'string' && field.config.from.trim()
            ? field.config.from.trim()
            : 'title';

    const [locked, setLocked] = React.useState<boolean>(() => {
        if (typeof initialLocked === 'boolean') return initialLocked;
        return strVal.trim().length > 0;
    });

    const sourceValue = rootData?.[sourceHandle];
    const sourceStr = typeof sourceValue === 'string' ? sourceValue : '';

    // Auto-sync slug from `from` field while unlocked.
    const prevSourceRef = React.useRef(sourceStr);
    React.useEffect(() => {
        if (locked || disabled) {
            prevSourceRef.current = sourceStr;
            return;
        }
        if (sourceStr !== prevSourceRef.current) {
            prevSourceRef.current = sourceStr;
            const generated = slugifyText(sourceStr);
            if (generated !== strVal) {
                onChange(generated);
            }
        }
    }, [disabled, locked, onChange, sourceStr, strVal]);

    const routePattern =
        typeof field.config?.route === 'string' ? field.config.route : context?.routePattern;
    const preview = renderRoutePreview(routePattern, strVal);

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
            headerMeta={locked && lockedHint ? <span>{lockedHint}</span> : undefined}
            footerMeta={
                <div className="flex items-center gap-1.5 font-mono text-[11px] text-ink-muted">
                    <Link2 className="h-3 w-3 shrink-0" aria-hidden="true" />
                    <span className="truncate">
                        <span>{preview.prefix}</span>
                        <span className="text-ink-secondary">{preview.slugPart}</span>
                    </span>
                </div>
            }
        >
            <div className="relative flex items-center">
                <Input
                    id={id}
                    name={name}
                    value={strVal}
                    onChange={(e) => {
                        setLocked(true);
                        onChange(e.target.value);
                    }}
                    onBlur={() => {
                        if (strVal.trim()) {
                            const normalized = slugifyText(strVal);
                            if (normalized && normalized !== strVal) {
                                onChange(normalized);
                            }
                        }
                        onBlur?.();
                    }}
                    readOnly={locked && Boolean(initialLocked)}
                    disabled={disabled}
                    placeholder="my-entry-slug"
                    aria-invalid={Boolean(error)}
                    className={cn(
                        'pr-9 font-mono text-[13px]',
                        locked && initialLocked && 'bg-subtle text-ink-secondary',
                    )}
                />
                <button
                    type="button"
                    disabled={disabled}
                    onClick={() => {
                        setLocked((prev) => {
                            const next = !prev;
                            if (!next && sourceStr) {
                                const generated = slugifyText(sourceStr);
                                if (generated) onChange(generated);
                            }
                            return next;
                        });
                    }}
                    aria-label={locked ? 'Unlock slug auto-sync' : 'Lock slug'}
                    aria-pressed={locked}
                    title={locked ? 'Slug locked — click to auto-sync from title' : 'Auto-syncing from title — click to lock'}
                    className="absolute right-1.5 inline-flex h-7 w-7 items-center justify-center rounded-sm text-ink-muted transition-colors hover:bg-subtle hover:text-ink disabled:opacity-40 cursor-pointer"
                >
                    {locked ? (
                        <Lock className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />
                    ) : (
                        <Unlock className="h-3.5 w-3.5 text-signal-strong" strokeWidth={1.75} aria-hidden="true" />
                    )}
                </button>
            </div>
        </FieldWrapper>
    );
}
