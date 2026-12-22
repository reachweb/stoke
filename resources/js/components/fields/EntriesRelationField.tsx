import * as React from 'react';
import { ChevronDown, ChevronUp, Plus, Search } from 'lucide-react';
import { FieldWrapper } from '@/components/fields/FieldWrapper';
import type { FieldComponentProps } from '@/components/fields/types';
import { ElementCard } from '@/components/studio/ElementCard';
import { ElementChip } from '@/components/studio/ElementChip';
import { useOptionalSlideoutStack } from '@/components/studio/SlideoutStackContext';
import { Button } from '@/components/ui/button';
import {
    Command,
    CommandEmpty,
    CommandGroup,
    CommandInput,
    CommandItem,
    CommandList,
} from '@/components/ui/command';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import { resolveCpPrefixFromDom } from '@/lib/csrf';
import { cn } from '@/lib/utils';
import type { ElementSummary } from '@/types/blueprint';

function getMaxItems(field: FieldComponentProps['field']): number | undefined {
    const rule = field.validate?.find(
        (r): r is { rule: 'max_items'; value: number } => r.rule === 'max_items',
    );
    if (rule) return rule.value;
    const cfg = field.config?.max_items;
    return typeof cfg === 'number' && cfg > 0 ? cfg : undefined;
}

/**
 * `entries` relation fieldtype component (`T4.7`):
 * - Searchable `Command` popover backed by `GET /cp/api/relations/entries`
 * - Renders `ElementCard` for single-entry relations (e.g. Author in `frame:dgj56fw6qs`)
 *   and sortable `ElementChip` items for multi-entry lists
 * - Clicking "Edit in Slideout" opens a Craft 5 `SlideoutDrawer` and refreshes chip metadata on save
 */
export function EntriesRelationField({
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
    const slideoutStack = useOptionalSlideoutStack();
    const isMultiple = Boolean(field.isMultiple ?? true);
    const maxItems = getMaxItems(field);
    const displayStyle =
        field.config?.display === 'card' || (!isMultiple && field.config?.display !== 'chip')
            ? 'card'
            : 'chip';

    const allowedCollections = React.useMemo(() => {
        const raw = field.config?.collections;
        return Array.isArray(raw) ? raw.filter((c): c is string => typeof c === 'string') : [];
    }, [field.config]);

    const selectedRefs = React.useMemo<string[]>(() => {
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
    const [options, setOptions] = React.useState<ElementSummary[]>([]);
    const [localCache, setLocalCache] = React.useState<Record<string, ElementSummary>>({});

    React.useEffect(() => {
        if (!open) return;
        const controller = new AbortController();
        const params = new URLSearchParams();
        if (allowedCollections.length > 0) {
            params.set('collections', allowedCollections.join(','));
        }
        if (query.trim()) {
            params.set('q', query.trim());
        }
        if (context?.site) {
            params.set('site', context.site);
        }

        const cpPrefix = resolveCpPrefixFromDom();
        fetch(`${cpPrefix}/api/relations/entries?${params.toString()}`, {
            credentials: 'same-origin',
            headers: { Accept: 'application/json' },
            signal: controller.signal,
        })
            .then((r) => (r.ok ? r.json() : { items: [] }))
            .then((body: { items?: ElementSummary[] }) => {
                const items = body.items ?? [];
                setOptions(items);
                setLocalCache((prev) => {
                    const next = { ...prev };
                    for (const item of items) {
                        next[item.id] = item;
                        next[item.slug] = item;
                    }
                    return next;
                });
            })
            .catch(() => {});

        return () => controller.abort();
    }, [allowedCollections, context?.site, open, query]);

    const resolveSummary = (ref: string): ElementSummary => {
        const found = context?.entriesByRef?.[ref] ?? localCache[ref];
        if (found) return found;
        const defaultCol = allowedCollections[0] ?? 'entries';
        const cpPrefix = resolveCpPrefixFromDom();
        return {
            id: ref,
            title: ref,
            subtitle: null,
            slug: ref,
            collection: defaultCol,
            collectionTitle: defaultCol,
            blueprint: defaultCol,
            blueprintTitle: defaultCol,
            status: 'draft',
            initials: ref.slice(0, 2).toUpperCase(),
            editUrl: `${cpPrefix}/collections/${defaultCol}/entries/${ref}`,
            jsonUrl: `${cpPrefix}/collections/${defaultCol}/entries/${ref}`,
        };
    };

    const emitNext = (refs: string[]) => {
        if (isMultiple) {
            onChange(refs);
        } else {
            onChange(refs[0] ?? null);
        }
        onBlur?.();
    };

    const handleAdd = (item: ElementSummary) => {
        setLocalCache((prev) => ({ ...prev, [item.id]: item, [item.slug]: item }));
        context?.onEntrySummaryUpdated?.(item);
        if (isMultiple) {
            if (selectedRefs.includes(item.id)) return;
            if (maxItems !== undefined && selectedRefs.length >= maxItems) return;
            emitNext([...selectedRefs, item.id]);
        } else {
            emitNext([item.id]);
            setOpen(false);
        }
    };

    const handleRemove = (ref: string) => {
        emitNext(selectedRefs.filter((r) => r !== ref));
    };

    const handleMove = (index: number, delta: -1 | 1) => {
        const target = index + delta;
        if (target < 0 || target >= selectedRefs.length) return;
        const copy = [...selectedRefs];
        const [moved] = copy.splice(index, 1);
        copy.splice(target, 0, moved);
        emitNext(copy);
    };

    const handleOpenSlideout = React.useCallback(
        (summary: ElementSummary) => {
            if (context?.onOpenEntrySlideout) {
                context.onOpenEntrySlideout(summary);
                return;
            }
            if (slideoutStack) {
                slideoutStack.openEntrySlideout({
                    title: `Edit ${summary.blueprintTitle} · ${summary.title}`,
                    parentTitle: context?.collectionTitle,
                    collection: summary.collection,
                    entryId: summary.id,
                    jsonUrl: summary.jsonUrl,
                    editUrl: summary.editUrl,
                    onSaved: (updated) => {
                        setLocalCache((prev) => ({
                            ...prev,
                            [updated.id]: updated,
                            [updated.slug]: updated,
                        }));
                        context?.onEntrySummaryUpdated?.(updated);
                    },
                });
            }
        },
        [context, slideoutStack],
    );

    const canAddMore =
        !disabled &&
        (isMultiple
            ? maxItems === undefined || selectedRefs.length < maxItems
            : selectedRefs.length === 0);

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
            headerMeta={
                maxItems !== undefined && isMultiple ? (
                    <span>
                        {selectedRefs.length} / {maxItems}
                    </span>
                ) : undefined
            }
        >
            <div
                className={cn(
                    'space-y-2',
                    error && 'rounded-md border border-danger p-2 ring-3 ring-danger/15',
                )}
            >
                {selectedRefs.length > 0 && (
                    <div
                        className={cn(
                            displayStyle === 'card'
                                ? 'space-y-2'
                                : 'flex flex-wrap items-center gap-1.5',
                        )}
                    >
                        {selectedRefs.map((ref, idx) => {
                            const summary = resolveSummary(ref);
                            const canSlideout = Boolean(
                                context?.onOpenEntrySlideout || slideoutStack,
                            );

                            if (displayStyle === 'card') {
                                return (
                                    <ElementCard
                                        key={ref}
                                        element={summary}
                                        disabled={disabled}
                                        onEditSlideout={canSlideout ? handleOpenSlideout : undefined}
                                        onRemove={() => handleRemove(ref)}
                                    />
                                );
                            }

                            return (
                                <div key={ref} className="inline-flex items-center gap-0.5">
                                    {isMultiple && selectedRefs.length > 1 && !disabled && (
                                        <div className="flex flex-col">
                                            <button
                                                type="button"
                                                disabled={idx === 0}
                                                onClick={() => handleMove(idx, -1)}
                                                aria-label={`Move ${summary.title} earlier`}
                                                className="inline-flex h-3 w-3 items-center justify-center text-ink-muted hover:text-ink disabled:opacity-30 cursor-pointer"
                                            >
                                                <ChevronUp className="h-2.5 w-2.5" aria-hidden="true" />
                                            </button>
                                            <button
                                                type="button"
                                                disabled={idx === selectedRefs.length - 1}
                                                onClick={() => handleMove(idx, 1)}
                                                aria-label={`Move ${summary.title} later`}
                                                className="inline-flex h-3 w-3 items-center justify-center text-ink-muted hover:text-ink disabled:opacity-30 cursor-pointer"
                                            >
                                                <ChevronDown className="h-2.5 w-2.5" aria-hidden="true" />
                                            </button>
                                        </div>
                                    )}
                                    <ElementChip
                                        element={summary}
                                        disabled={disabled}
                                        onEditSlideout={canSlideout ? handleOpenSlideout : undefined}
                                        onRemove={() => handleRemove(ref)}
                                    />
                                </div>
                            );
                        })}
                    </div>
                )}

                {canAddMore && (
                    <Popover open={open} onOpenChange={setOpen}>
                        <PopoverTrigger asChild>
                            <Button
                                id={id}
                                type="button"
                                variant="outline"
                                size="sm"
                                className="gap-1.5 text-ink-secondary"
                            >
                                <Plus className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />
                                <span>
                                    {selectedRefs.length > 0
                                        ? `Add ${field.display.toLowerCase()}`
                                        : `Select ${field.display.toLowerCase()}`}
                                </span>
                            </Button>
                        </PopoverTrigger>
                        <PopoverContent align="start" className="w-[320px] p-0">
                            <Command shouldFilter={false}>
                                <div className="flex items-center border-b border-border px-2.5">
                                    <Search
                                        className="mr-2 h-3.5 w-3.5 shrink-0 text-ink-muted"
                                        aria-hidden="true"
                                    />
                                    <CommandInput
                                        value={query}
                                        onValueChange={setQuery}
                                        placeholder={`Search ${field.display.toLowerCase()}…`}
                                        className="h-9 text-[13px]"
                                    />
                                </div>
                                <CommandList className="max-h-60 p-1">
                                    <CommandEmpty className="py-5 text-xs">
                                        No matching entries.
                                    </CommandEmpty>
                                    <CommandGroup>
                                        {options
                                            .filter((opt) => !selectedRefs.includes(opt.id))
                                            .map((item) => (
                                                <CommandItem
                                                    key={item.id}
                                                    value={item.id}
                                                    onSelect={() => handleAdd(item)}
                                                    className="flex items-center justify-between gap-2 text-[13px]"
                                                >
                                                    <div className="min-w-0 flex-1">
                                                        <div className="truncate font-medium text-ink">
                                                            {item.title}
                                                        </div>
                                                        {item.subtitle && (
                                                            <div className="truncate text-[11px] text-ink-muted">
                                                                {item.subtitle}
                                                            </div>
                                                        )}
                                                    </div>
                                                    <span className="shrink-0 font-mono text-[11px] text-ink-muted">
                                                        {item.collectionTitle}
                                                    </span>
                                                </CommandItem>
                                            ))}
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
