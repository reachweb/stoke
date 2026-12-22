import * as React from 'react';
import { AlertCircle, Globe2, LayoutTemplate, Tag } from 'lucide-react';
import { Checkbox } from '@/components/ui/checkbox';
import { collectionIcon } from '@/lib/collectionIcon';
import type { TaxonomyCollectionOption, TermHolder } from '@/types/blueprint';

/** Route terms are served at when `taxonomy.yaml` has no `route`. */
export function defaultTaxonomyRoute(handle: string): string {
    return `/${handle.trim() || 'handle'}/{slug}`;
}

/** `a Tags field` / `an Industries field`. */
export function fieldPhrase(title: string): string {
    const name = title.trim();
    if (!name) return 'a field for these terms';
    return `${/^[aeiou]/i.test(name) ? 'an' : 'a'} ${name} field`;
}

/**
 * Splits server errors into those with a field on screen and the rest, joined under `form`, so no
 * message is dropped.
 */
export function placeFormErrors(
    errors: Record<string, string>,
    shownFields: readonly string[],
    fallback: string,
): Record<string, string> {
    const placed: Record<string, string> = {};
    const rest: string[] = [];
    for (const [key, message] of Object.entries(errors)) {
        if (shownFields.includes(key)) placed[key] = message;
        else rest.push(message);
    }
    if (rest.length > 0) placed.form = rest.join(' ');
    else if (Object.keys(placed).length === 0) placed.form = fallback;
    return placed;
}

/** Title of a holder, with its site when the list has the same one on several sites. */
export function holderLabel(holder: TermHolder, all: readonly TermHolder[]): string {
    const repeated = all.some(
        (h) => h.kind === holder.kind && h.handle === holder.handle && h.site !== holder.site,
    );
    return repeated && holder.site ? `${holder.title} (${holder.site})` : holder.title;
}

/** `editUrl` tells apart defaults of fields with the same handle in different Blueprints. */
export function holderKey({ kind, site, handle, editUrl }: TermHolder): string {
    return [kind, site, handle, editUrl].join(' ');
}

/** `1 global`, `2 other terms`, `1 field default`; kinds that aren't in the list are left out. */
export function countHolders(holders: readonly TermHolder[]): string[] {
    const names = {
        global: ['global', 'globals'],
        term: ['other term', 'other terms'],
        default: ['field default', 'field defaults'],
    } as const;
    return (['global', 'term', 'default'] as const).flatMap((kind) => {
        const count = holders.filter((h) => h.kind === kind).length;
        const [one, many] = names[kind];
        return count > 0 ? [pluralize(count, one, many)] : [];
    });
}

export function HolderIcon({ kind }: { kind: TermHolder['kind'] }) {
    const Icon = { global: Globe2, term: Tag, default: LayoutTemplate }[kind];
    return (
        <Icon
            className="h-3.5 w-3.5 shrink-0 text-ink-muted"
            strokeWidth={1.75}
            aria-hidden="true"
        />
    );
}

/** `a`, `a and b`, `a, b and c`. */
export function joinWords(parts: readonly string[]): string {
    if (parts.length < 2) return parts.join('');
    return `${parts.slice(0, -1).join(', ')} and ${parts[parts.length - 1]}`;
}

export function pluralize(count: number, one: string, many: string): string {
    return `${count} ${count === 1 ? one : many}`;
}

export function InlineFieldError({ id, children }: { id?: string; children: React.ReactNode }) {
    return (
        <div id={id} role="alert" className="flex items-start gap-1.5 text-[12.5px] text-danger">
            <AlertCircle
                className="mt-0.5 h-3.5 w-3.5 shrink-0"
                strokeWidth={1.75}
                aria-hidden="true"
            />
            <span>{children}</span>
        </div>
    );
}

export function FormErrorBanner({ children }: { children: React.ReactNode }) {
    return (
        <div
            role="alert"
            className="flex items-start gap-2 rounded-md border border-danger-border bg-danger-soft px-3 py-2 text-[13px] text-danger"
        >
            <AlertCircle className="mt-0.5 h-4 w-4 shrink-0" strokeWidth={1.75} aria-hidden="true" />
            <div className="min-w-0 flex-1">{children}</div>
        </div>
    );
}

/** "Used by" checkboxes shared by the create dialog and the settings slideout. */
export function CollectionPicker({
    idPrefix,
    description,
    options,
    selected,
    onChange,
    disabled = false,
    error,
}: {
    idPrefix: string;
    description: React.ReactNode;
    options: TaxonomyCollectionOption[];
    selected: string[];
    onChange: (next: string[]) => void;
    disabled?: boolean;
    error?: string;
}) {
    const descriptionId = `${idPrefix}-collections-description`;
    const errorId = `${idPrefix}-collections-error`;
    return (
        <fieldset
            aria-describedby={error ? `${descriptionId} ${errorId}` : descriptionId}
            className="space-y-1.5">
            <legend className="text-[13px] font-medium text-ink">Used by</legend>
            <div
                id={descriptionId}
                className="text-[12.5px] leading-[18px] text-ink-secondary"
            >
                {description}
            </div>
            <div className="grid max-h-56 grid-cols-1 gap-x-4 overflow-y-auto rounded-md border border-border px-3.5 py-1.5 sm:grid-cols-2">
                {options.map((option) => {
                    const Icon = collectionIcon(option.handle);
                    const inputId = `${idPrefix}-collection-${option.handle}`;
                    return (
                        <div key={option.handle} className="flex h-8 min-w-0 items-center gap-2.5">
                            <Checkbox
                                id={inputId}
                                checked={selected.includes(option.handle)}
                                disabled={disabled}
                                aria-invalid={Boolean(error)}
                                aria-describedby={error ? errorId : undefined}
                                onCheckedChange={(checked) =>
                                    onChange(
                                        checked
                                            ? [...selected, option.handle]
                                            : selected.filter((h) => h !== option.handle),
                                    )
                                }
                            />
                            <label
                                htmlFor={inputId}
                                className="flex min-w-0 cursor-pointer items-center gap-2 text-[13px] text-ink"
                            >
                                <Icon
                                    className="h-4 w-4 shrink-0 text-ink-muted"
                                    strokeWidth={1.75}
                                    aria-hidden="true"
                                />
                                <span className="truncate">{option.title}</span>
                            </label>
                        </div>
                    );
                })}
            </div>
            {error && <InlineFieldError id={errorId}>{error}</InlineFieldError>}
        </fieldset>
    );
}
