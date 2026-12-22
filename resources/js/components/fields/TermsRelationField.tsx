import * as React from 'react';
import { Plus, Tag, X } from 'lucide-react';
import { toast } from 'sonner';
import { FieldWrapper } from '@/components/fields/FieldWrapper';
import type { FieldComponentProps } from '@/components/fields/types';
import {
    Command,
    CommandEmpty,
    CommandGroup,
    CommandInput,
    CommandItem,
    CommandList,
} from '@/components/ui/command';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import { buildJsonHeaders, cpFetch, resolveCpPrefixFromDom } from '@/lib/csrf';
import { cn } from '@/lib/utils';
import type { TermSummary } from '@/types/blueprint';

/**
 * `terms` relation fieldtype component (`T4.7`): tag pill combobox matching the `Tags` field
 * in Paraframe `frame:dgj56fw6qs` (`Rust ×`, `Architecture ×`, `MCP ×`, `Add...`), with
 * optional inline "Create new term" backed by `POST /cp/api/taxonomies/{handle}/terms`.
 */
export function TermsRelationField({
    field,
    name,
    id,
    value,
    onChange,
    onBlur,
    error,
    disabled,
    context,
}: FieldComponentProps<string | string[] | null | undefined>) {
    const isMultiple = Boolean(field.isMultiple ?? true);
    const allowCreate = field.config?.allow_create !== false;

    const allowedTaxonomies = React.useMemo(() => {
        const raw = field.config?.taxonomies;
        if (Array.isArray(raw)) {
            return raw.filter((t): t is string => typeof t === 'string' && t.trim().length > 0);
        }
        if (typeof field.config?.taxonomy === 'string' && field.config.taxonomy.trim()) {
            return [field.config.taxonomy.trim()];
        }
        return [field.handle];
    }, [field.config, field.handle]);

    const selectedSlugs = React.useMemo<string[]>(() => {
        if (Array.isArray(value)) {
            return value.filter((v): v is string => typeof v === 'string' && v.trim().length > 0);
        }
        if (typeof value === 'string' && value.trim().length > 0) {
            return [value];
        }
        return [];
    }, [value]);

    const [open, setOpen] = React.useState(false);
    const [query, setQuery] = React.useState('');
    const [options, setOptions] = React.useState<TermSummary[]>([]);
    const [localCache, setLocalCache] = React.useState<Record<string, TermSummary>>({});
    const [creating, setCreating] = React.useState(false);

    React.useEffect(() => {
        if (!open) return;
        const controller = new AbortController();
        const params = new URLSearchParams();
        if (allowedTaxonomies.length > 0) {
            params.set('taxonomies', allowedTaxonomies.join(','));
        }
        if (query.trim()) {
            params.set('q', query.trim());
        }
        if (context?.site) {
            params.set('site', context.site);
        }

        const cpPrefix = resolveCpPrefixFromDom();
        fetch(`${cpPrefix}/api/relations/terms?${params.toString()}`, {
            credentials: 'same-origin',
            headers: { Accept: 'application/json' },
            signal: controller.signal,
        })
            .then((r) => (r.ok ? r.json() : { items: [] }))
            .then((body: { items?: TermSummary[] }) => {
                const items = body.items ?? [];
                setOptions(items);
                setLocalCache((prev) => {
                    const next = { ...prev };
                    for (const item of items) {
                        next[item.slug] = item;
                        next[item.id] = item;
                    }
                    return next;
                });
            })
            .catch(() => {});

        return () => controller.abort();
    }, [allowedTaxonomies, context?.site, open, query]);

    const labelFor = (ref: string): string =>
        context?.termsByRef?.[ref]?.title ?? localCache[ref]?.title ?? ref;

    const emitNext = (slugs: string[]) => {
        if (isMultiple) {
            onChange(slugs);
        } else {
            onChange(slugs[0] ?? null);
        }
        onBlur?.();
    };

    const addTerm = (term: TermSummary) => {
        setLocalCache((prev) => ({ ...prev, [term.slug]: term, [term.id]: term }));
        context?.onTermSummaryUpdated?.(term);
        if (isMultiple) {
            if (!selectedSlugs.includes(term.slug)) {
                emitNext([...selectedSlugs, term.slug]);
            }
        } else {
            emitNext([term.slug]);
            setOpen(false);
        }
        setQuery('');
    };

    const removeTerm = (slug: string) => {
        emitNext(selectedSlugs.filter((s) => s !== slug));
    };

    const handleCreateInline = async () => {
        const trimmed = query.trim();
        const targetTax = allowedTaxonomies[0];
        if (!trimmed || !targetTax || creating) return;
        setCreating(true);
        try {
            const cpPrefix = resolveCpPrefixFromDom();
            const resp = await cpFetch(
                `${cpPrefix}/api/taxonomies/${encodeURIComponent(targetTax)}/terms`,
                {
                    method: 'POST',
                    credentials: 'same-origin',
                    headers: buildJsonHeaders(),
                    body: JSON.stringify({
                        title: trimmed,
                        site: context?.site,
                    }),
                },
                { cpPrefix },
            );
            const body = (await resp.json().catch(() => ({}))) as {
                term?: TermSummary;
                message?: string;
            };
            if (!resp.ok || !body.term) {
                toast.error(body.message || 'Could not create term.');
                return;
            }
            addTerm(body.term);
            toast.success(`Added term "${body.term.title}".`);
        } catch {
            toast.error('Network error while creating term.');
        } finally {
            setCreating(false);
        }
    };

    const exactExists = options.some(
        (opt) =>
            opt.title.toLowerCase() === query.trim().toLowerCase() ||
            opt.slug.toLowerCase() === query.trim().toLowerCase(),
    );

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
                data-field-control="true"
                className={cn(
                    'flex min-h-[var(--input-height)] flex-wrap items-center gap-1.5 rounded-sm border bg-surface px-2 py-1.5 transition-colors',
                    error
                        ? 'border-danger ring-3 ring-danger/15'
                        : 'border-border-strong focus-within:border-border-focus',
                )}
            >
                {selectedSlugs.map((slug) => (
                    <span
                        key={slug}
                        className="inline-flex h-6 items-center gap-1 rounded-sm border border-border bg-subtle px-2 text-xs font-medium text-ink"
                    >
                        <span>{labelFor(slug)}</span>
                        {!disabled && (
                            <button
                                type="button"
                                onClick={() => removeTerm(slug)}
                                aria-label={`Remove ${labelFor(slug)}`}
                                className="inline-flex h-3.5 w-3.5 items-center justify-center rounded-sm text-ink-muted hover:text-ink cursor-pointer"
                            >
                                <X className="h-3 w-3" strokeWidth={2} aria-hidden="true" />
                            </button>
                        )}
                    </span>
                ))}

                {!disabled && (
                    <Popover open={open} onOpenChange={setOpen}>
                        <PopoverTrigger asChild>
                            <button
                                id={id}
                                type="button"
                                className="inline-flex h-6 items-center gap-1 rounded-sm px-1.5 text-xs text-ink-muted transition-colors hover:bg-subtle hover:text-ink cursor-pointer"
                            >
                                <span>Add…</span>
                            </button>
                        </PopoverTrigger>
                        <PopoverContent align="start" className="w-[260px] p-0">
                            <Command shouldFilter={false}>
                                <div className="border-b border-border px-2.5">
                                    <CommandInput
                                        value={query}
                                        onValueChange={setQuery}
                                        placeholder={`Search or create ${field.display.toLowerCase()}…`}
                                        className="h-9 text-[13px]"
                                    />
                                </div>
                                <CommandList className="max-h-56 p-1">
                                    <CommandEmpty className="py-4 text-xs">
                                        {allowCreate && query.trim()
                                            ? 'No existing term matches.'
                                            : 'No matching terms.'}
                                    </CommandEmpty>
                                    <CommandGroup>
                                        {options
                                            .filter((opt) => !selectedSlugs.includes(opt.slug))
                                            .map((term) => (
                                                <CommandItem
                                                    key={term.id}
                                                    value={term.slug}
                                                    onSelect={() => addTerm(term)}
                                                    className="flex items-center justify-between gap-2 text-[13px]"
                                                >
                                                    <span className="flex min-w-0 items-center gap-1.5">
                                                        <Tag
                                                            className="h-3 w-3 shrink-0 text-ink-muted"
                                                            aria-hidden="true"
                                                        />
                                                        <span className="truncate">{term.title}</span>
                                                    </span>
                                                    <span className="font-mono text-[11px] text-ink-muted">
                                                        {term.slug}
                                                    </span>
                                                </CommandItem>
                                            ))}
                                        {allowCreate &&
                                            query.trim().length > 0 &&
                                            !exactExists &&
                                            allowedTaxonomies.length > 0 && (
                                                <CommandItem
                                                    value={`__create_${query.trim()}`}
                                                    disabled={creating}
                                                    onSelect={() => void handleCreateInline()}
                                                    className="gap-1.5 text-[13px] font-medium text-ink"
                                                >
                                                    <Plus className="h-3.5 w-3.5" aria-hidden="true" />
                                                    <span>
                                                        Create &ldquo;{query.trim()}&rdquo;
                                                    </span>
                                                </CommandItem>
                                            )}
                                    </CommandGroup>
                                </CommandList>
                            </Command>
                        </PopoverContent>
                    </Popover>
                )}
            </div>
        </FieldWrapper>
    );
}
