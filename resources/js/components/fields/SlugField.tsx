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

export interface RoutePreviewContext {
    parentUri?: string | null;
    publishedAt?: string | null;
    collection?: string | null;
    site?: string | null;
    id?: string | null;
}

export interface RoutePreviewParts {
    prefix: string;
    slugPart: string;
    suffix: string;
}

function normalizeRouteUri(raw: string): string {
    const trimmed = raw.trim();
    if (!trimmed) {
        return '/';
    }
    const withLeading = trimmed.startsWith('/') ? trimmed : `/${trimmed}`;
    const collapsed = withLeading.replace(/\/{2,}/g, '/');
    if (collapsed.length > 1 && collapsed.endsWith('/')) {
        return collapsed.slice(0, -1);
    }
    return collapsed || '/';
}

function extractUtcDateParts(publishedAt: string | null | undefined): {
    year: string;
    month: string;
    day: string;
} {
    const trimmed = typeof publishedAt === 'string' ? publishedAt.trim() : '';
    if (!trimmed) {
        return { year: '', month: '', day: '' };
    }
    const parsed = new Date(trimmed);
    if (Number.isNaN(parsed.getTime())) {
        return { year: '', month: '', day: '' };
    }
    return {
        year: String(parsed.getUTCFullYear()).padStart(4, '0'),
        month: String(parsed.getUTCMonth() + 1).padStart(2, '0'),
        day: String(parsed.getUTCDate()).padStart(2, '0'),
    };
}

/**
 * Computes the live public URI preview matching `stoke_core::store::substitute_entry_route`
 * and `normalize_uri`.
 *
 * - Returns `null` when no route pattern is configured (unrouted collections have no public URL).
 * - Preserves literal routes without `{slug}` (e.g. `route: /` previews as `/`, never `/home`).
 * - Substitutes `{parent_uri}`, `{year}`, `{month}`, `{day}` (UTC from `publishedAt`),
 *   `{collection}`, `{site}`, and `{id}` cleanly.
 */
export function renderRoutePreview(
    routePattern: string | null | undefined,
    slug: string,
    ctx?: RoutePreviewContext,
): RoutePreviewParts | null {
    const trimmedPattern = typeof routePattern === 'string' ? routePattern.trim() : '';
    if (!trimmedPattern) {
        return null;
    }

    const parentUri = (ctx?.parentUri ?? '').trim().replace(/^\/+|\/+$/g, '');
    const { year, month, day } = extractUtcDateParts(ctx?.publishedAt);
    const collection = (ctx?.collection ?? '').trim();
    const site = (ctx?.site ?? '').trim();
    const entryId = (ctx?.id ?? '').trim() || '{id}';

    const substitutedBase = trimmedPattern
        .replaceAll('{parent_uri}', parentUri)
        .replaceAll('{year}', year)
        .replaceAll('{month}', month)
        .replaceAll('{day}', day)
        .replaceAll('{collection}', collection)
        .replaceAll('{site}', site)
        .replaceAll('{id}', entryId);

    if (!substitutedBase.includes('{slug}')) {
        return {
            prefix: normalizeRouteUri(substitutedBase),
            slugPart: '',
            suffix: '',
        };
    }

    const cleanSlug = slug.trim().replace(/^\/+|\/+$/g, '') || 'your-slug';
    const sentinel = '\u0000STOKE_SLUG\u0000';
    const withSentinel = substitutedBase
        .replace('{slug}', sentinel)
        .replaceAll('{slug}', cleanSlug);
    const normalized = normalizeRouteUri(withSentinel);
    const sentinelIdx = normalized.indexOf(sentinel);
    if (sentinelIdx === -1) {
        return {
            prefix: normalized,
            slugPart: '',
            suffix: '',
        };
    }

    return {
        prefix: normalized.slice(0, sentinelIdx),
        slugPart: cleanSlug,
        suffix: normalized.slice(sentinelIdx + sentinel.length),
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

    // Only the entry/term's own top-level `slug` field inherits the collection/taxonomy
    // `routePattern` from context; blueprint/block `data.*` slug fields must declare an
    // explicit `config.route` to show a public URL preview.
    const routePattern =
        typeof field.config?.route === 'string'
            ? field.config.route
            : name === 'slug'
              ? context?.routePattern
              : undefined;
    const preview = renderRoutePreview(routePattern, strVal, {
        parentUri: context?.parentUri,
        publishedAt: context?.publishedAt,
        collection: context?.collectionHandle,
        site: context?.site,
        id: context?.entryId,
    });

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
                preview ? (
                    <div className="flex items-center gap-1.5 font-mono text-[11px] text-ink-muted">
                        <Link2 className="h-3 w-3 shrink-0" aria-hidden="true" />
                        <span className="truncate" data-testid="slug-route-preview">
                            <span>{preview.prefix}</span>
                            {preview.slugPart && (
                                <span className="text-ink-secondary">{preview.slugPart}</span>
                            )}
                            {preview.suffix && <span>{preview.suffix}</span>}
                        </span>
                    </div>
                ) : undefined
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
