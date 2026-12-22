import * as React from 'react';
import { FileText, Globe, Mail, Search, X } from 'lucide-react';
import { FieldWrapper } from '@/components/fields/FieldWrapper';
import type { FieldComponentProps } from '@/components/fields/types';
import { ElementChip } from '@/components/studio/ElementChip';
import {
    Command,
    CommandEmpty,
    CommandGroup,
    CommandInput,
    CommandItem,
    CommandList,
} from '@/components/ui/command';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import { Switch } from '@/components/ui/switch';
import { resolveCpPrefixFromDom } from '@/lib/csrf';
import { cn } from '@/lib/utils';
import type { ElementSummary, LinkFieldValue } from '@/types/blueprint';

type LinkKind = 'entry' | 'url' | 'email';

const LINK_MODES: ReadonlyArray<{ kind: LinkKind; label: string; icon: typeof Globe }> = [
    { kind: 'entry', label: 'Entry', icon: FileText },
    { kind: 'url', label: 'Custom URL', icon: Globe },
    { kind: 'email', label: 'Email', icon: Mail },
];

/**
 * `link` fieldtype component (`T4.7`): segmented toggle (`Entry` | `Custom URL` | `Email`),
 * target `_blank` (`new_tab`) switch, and optional custom label matching `stoke-core`'s
 * discriminated `Link` JSON Schema (`kind: 'url' | 'entry' | 'email'`).
 */
export function LinkField({
    field,
    name,
    id,
    value,
    onChange,
    onBlur,
    error,
    disabled,
    context,
}: FieldComponentProps<LinkFieldValue | null | undefined>) {
    const currentKind: LinkKind = value?.kind ?? 'url';
    const [mode, setMode] = React.useState<LinkKind>(currentKind);
    const [pickerOpen, setPickerOpen] = React.useState(false);
    const [query, setQuery] = React.useState('');
    const [results, setResults] = React.useState<ElementSummary[]>([]);

    React.useEffect(() => {
        if (value?.kind) {
            setMode(value.kind);
        }
    }, [value?.kind]);

    const allowedCollections = React.useMemo(() => {
        const raw = field.config?.collections;
        return Array.isArray(raw) ? raw.filter((c): c is string => typeof c === 'string') : [];
    }, [field.config]);

    React.useEffect(() => {
        if (!pickerOpen) return;
        const controller = new AbortController();
        const params = new URLSearchParams();
        if (allowedCollections.length > 0) params.set('collections', allowedCollections.join(','));
        if (query.trim()) params.set('q', query.trim());
        if (context?.site) params.set('site', context.site);

        const cpPrefix = resolveCpPrefixFromDom();
        fetch(`${cpPrefix}/api/relations/entries?${params.toString()}`, {
            credentials: 'same-origin',
            headers: { Accept: 'application/json' },
            signal: controller.signal,
        })
            .then((r) => (r.ok ? r.json() : { items: [] }))
            .then((data: { items?: ElementSummary[] }) => {
                setResults(data.items ?? []);
            })
            .catch(() => {});

        return () => controller.abort();
    }, [allowedCollections, context?.site, pickerOpen, query]);

    const labelVal = value?.label ?? '';
    const newTabVal = Boolean(value?.new_tab);

    const switchMode = (nextKind: LinkKind) => {
        setMode(nextKind);
        if (!value) return;
        if (nextKind === 'url') {
            onChange({ kind: 'url', url: '', label: value.label ?? null, new_tab: newTabVal });
        } else if (nextKind === 'entry') {
            onChange({ kind: 'entry', entry_id: '', label: value.label ?? null, new_tab: newTabVal });
        } else {
            onChange({ kind: 'email', email: '', label: value.label ?? null, new_tab: newTabVal });
        }
    };

    const selectedEntryRef = value?.kind === 'entry' ? value.entry_id : '';
    const selectedEntrySummary =
        (selectedEntryRef && context?.entriesByRef?.[selectedEntryRef]) ||
        results.find((r) => r.id === selectedEntryRef || r.slug === selectedEntryRef) ||
        null;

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
                    'space-y-3 rounded-md border bg-surface p-3',
                    error ? 'border-danger ring-3 ring-danger/15' : 'border-border',
                )}
            >
                {/* Segmented Mode Selector */}
                <div className="flex items-center justify-between gap-2">
                    <div
                        role="group"
                        aria-label={`${field.display} target type`}
                        className="inline-flex rounded-sm border border-border bg-subtle p-0.5"
                    >
                        {LINK_MODES.map(({ kind, label, icon: Icon }) => {
                            const active = mode === kind;
                            return (
                                <button
                                    key={kind}
                                    type="button"
                                    disabled={disabled}
                                    aria-pressed={active}
                                    onClick={() => switchMode(kind)}
                                    className={cn(
                                        'inline-flex h-7 items-center gap-1.5 rounded-[4px] px-2.5 text-xs font-medium transition-colors cursor-pointer',
                                        active
                                            ? 'bg-surface text-ink shadow-sm'
                                            : 'text-ink-muted hover:text-ink',
                                    )}
                                >
                                    <Icon className="h-3.5 w-3.5" aria-hidden="true" />
                                    <span>{label}</span>
                                </button>
                            );
                        })}
                    </div>

                    {!field.required && value && !disabled && (
                        <button
                            type="button"
                            onClick={() => onChange(null)}
                            aria-label={`Clear ${field.display}`}
                            className="inline-flex items-center gap-1 text-xs text-ink-muted hover:text-ink cursor-pointer"
                        >
                            <X className="h-3 w-3" aria-hidden="true" />
                            <span>Clear</span>
                        </button>
                    )}
                </div>

                {/* Target Control */}
                {mode === 'url' && (() => {
                    const urlStr = value?.kind === 'url' ? value.url : '';
                    const trimmed = urlStr.trim();
                    const unsafeScheme =
                        trimmed.length > 0 &&
                        !/^(?:https?:\/\/|\/|#)/i.test(trimmed) &&
                        /^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(trimmed);
                    return (
                        <div className="space-y-1">
                            <Input
                                id={id}
                                type="text"
                                value={urlStr}
                                onChange={(e) => {
                                    const nextUrl = e.target.value;
                                    if (!nextUrl && !field.required && !labelVal) {
                                        onChange(null);
                                        return;
                                    }
                                    onChange({
                                        kind: 'url',
                                        url: nextUrl,
                                        label: labelVal || null,
                                        new_tab: newTabVal,
                                    });
                                }}
                                onBlur={onBlur}
                                placeholder="https://example.com or /about"
                                disabled={disabled}
                                aria-invalid={Boolean(error || unsafeScheme)}
                                className="font-mono text-[13px]"
                            />
                            {unsafeScheme && !error && (
                                <p role="alert" className="text-xs font-medium text-danger">
                                    URL must start with https://, http://, or /
                                </p>
                            )}
                        </div>
                    );
                })()}

                {mode === 'email' && (
                    <Input
                        id={id}
                        type="email"
                        value={value?.kind === 'email' ? value.email : ''}
                        onChange={(e) => {
                            const nextEmail = e.target.value;
                            if (!nextEmail && !field.required && !labelVal) {
                                onChange(null);
                                return;
                            }
                            onChange({
                                kind: 'email',
                                email: nextEmail,
                                label: labelVal || null,
                                new_tab: newTabVal,
                            });
                        }}
                        onBlur={onBlur}
                        placeholder="editorial@fieldnotes.dev"
                        disabled={disabled}
                        aria-invalid={Boolean(error)}
                    />
                )}

                {mode === 'entry' && (
                    <div className="space-y-2">
                        {selectedEntrySummary ? (
                            <ElementChip
                                element={selectedEntrySummary}
                                disabled={disabled}
                                onEditSlideout={context?.onOpenEntrySlideout}
                                onRemove={() => onChange(null)}
                            />
                        ) : selectedEntryRef ? (
                            <div className="inline-flex items-center gap-1.5 rounded-sm border border-border bg-subtle px-2 py-1 font-mono text-xs text-ink">
                                <span>{selectedEntryRef}</span>
                                {!disabled && (
                                    <button
                                        type="button"
                                        onClick={() => onChange(null)}
                                        aria-label="Remove entry link"
                                        className="text-ink-muted hover:text-ink cursor-pointer"
                                    >
                                        <X className="h-3 w-3" aria-hidden="true" />
                                    </button>
                                )}
                            </div>
                        ) : null}

                        <Popover open={pickerOpen} onOpenChange={setPickerOpen}>
                            <PopoverTrigger asChild>
                                <button
                                    id={id}
                                    type="button"
                                    disabled={disabled}
                                    className="flex h-[var(--input-height)] w-full items-center gap-2 rounded-sm border border-border-strong bg-surface px-3 text-left text-sm text-ink-muted hover:bg-subtle/40 cursor-pointer"
                                >
                                    <Search className="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
                                    <span>
                                        {selectedEntryRef ? 'Change linked entry…' : 'Choose an entry…'}
                                    </span>
                                </button>
                            </PopoverTrigger>
                            <PopoverContent align="start" className="w-[320px] p-0">
                                <Command shouldFilter={false}>
                                    <div className="border-b border-border px-2.5">
                                        <CommandInput
                                            value={query}
                                            onValueChange={setQuery}
                                            placeholder="Search entries…"
                                            className="h-9 text-[13px]"
                                        />
                                    </div>
                                    <CommandList className="max-h-56 p-1">
                                        <CommandEmpty className="py-5 text-xs">
                                            No matching entries.
                                        </CommandEmpty>
                                        <CommandGroup>
                                            {results.map((item) => (
                                                <CommandItem
                                                    key={item.id}
                                                    value={item.id}
                                                    onSelect={() => {
                                                        context?.onEntrySummaryUpdated?.(item);
                                                        onChange({
                                                            kind: 'entry',
                                                            entry_id: item.id,
                                                            label: labelVal || null,
                                                            new_tab: newTabVal,
                                                        });
                                                        setPickerOpen(false);
                                                    }}
                                                    className="flex items-center justify-between gap-2 text-[13px]"
                                                >
                                                    <span className="truncate font-medium text-ink">
                                                        {item.title}
                                                    </span>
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
                    </div>
                )}

                {/* Label & New Tab Controls */}
                <div className="grid grid-cols-1 gap-3 border-t border-border-row pt-2.5 sm:grid-cols-2 sm:items-center">
                    <Input
                        type="text"
                        aria-label={`${field.display} custom label`}
                        placeholder="Custom label (optional)"
                        value={labelVal}
                        disabled={disabled}
                        onChange={(e) => {
                            const nextLabel = e.target.value || null;
                            if (value) {
                                onChange({ ...value, label: nextLabel });
                            } else if (mode === 'url') {
                                onChange({ kind: 'url', url: '', label: nextLabel, new_tab: newTabVal });
                            }
                        }}
                        className="h-8 text-[13px]"
                    />

                    <div className="flex items-center justify-between gap-2 sm:justify-end">
                        <Label htmlFor={`${id}-new-tab`} className="cursor-pointer text-xs text-ink-secondary">
                            Open in new tab
                        </Label>
                        <Switch
                            id={`${id}-new-tab`}
                            checked={newTabVal}
                            disabled={disabled || !value}
                            onCheckedChange={(checked) => {
                                if (!value) return;
                                onChange({ ...value, new_tab: Boolean(checked) });
                            }}
                        />
                    </div>
                </div>
            </div>
        </FieldWrapper>
    );
}
