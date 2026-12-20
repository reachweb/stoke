import { ExternalLink, X } from 'lucide-react';
import { cn } from '@/lib/utils';
import type { ElementSummary } from '@/types/blueprint';

const STATUS_DOT_CLASS: Record<string, { dot: string; label: string }> = {
    published: { dot: 'bg-published', label: 'Published' },
    draft: { dot: 'bg-draft', label: 'Draft' },
    in_review: { dot: 'bg-review', label: 'In Review' },
    scheduled: { dot: 'bg-scheduled', label: 'Scheduled' },
    archived: { dot: 'bg-ink-muted', label: 'Archived' },
};

export interface ElementCardProps {
    element: ElementSummary;
    onEditSlideout?: (element: ElementSummary) => void;
    onRemove?: (element: ElementSummary) => void;
    showExcerpt?: boolean;
    disabled?: boolean;
    className?: string;
}

/**
 * Craft CMS 5-inspired Element Card matching the Author card in Paraframe `frame:dgj56fw6qs`
 * and `frame:f5i469orqq`: avatar/initials with status dot, title, subtitle/slug, optional excerpt,
 * and quick open-in-slideout + remove triggers.
 */
export function ElementCard({
    element,
    onEditSlideout,
    onRemove,
    showExcerpt = false,
    disabled = false,
    className,
}: ElementCardProps) {
    const statusInfo = STATUS_DOT_CLASS[element.status] ?? STATUS_DOT_CLASS.draft;

    return (
        <div
            tabIndex={disabled ? undefined : -1}
            data-field-focus-target=""
            className={cn(
                'stoke-element-card flex items-center gap-3 rounded-md border border-border bg-surface px-3 py-2.5 transition-colors hover:border-border-strong focus:outline-2 focus:outline-offset-2 focus:outline-border-focus',
                disabled && 'opacity-60',
                className,
            )}
        >
            {/* Avatar / Monogram with Status Dot */}
            <div className="relative h-8 w-8 shrink-0">
                {element.avatarUrl ? (
                    <img
                        src={element.avatarUrl}
                        alt={element.title}
                        className="h-8 w-8 rounded-full border border-border object-cover"
                    />
                ) : (
                    <span
                        className="grid h-8 w-8 place-items-center rounded-full border border-border bg-subtle text-[11px] font-semibold text-ink-secondary"
                        aria-hidden="true"
                    >
                        {element.initials}
                    </span>
                )}
                <span
                    className={cn(
                        'absolute -bottom-0.5 -right-0.5 h-2.5 w-2.5 rounded-full ring-2 ring-surface',
                        statusInfo.dot,
                    )}
                    title={statusInfo.label}
                    aria-label={`Status: ${statusInfo.label}`}
                />
            </div>

            {/* Body */}
            <div className="min-w-0 flex-1">
                <div className="truncate text-[13.5px] font-medium leading-tight text-ink">
                    {element.title}
                </div>
                <div className="mt-0.5 truncate text-xs text-ink-muted">
                    {element.subtitle ? (
                        element.subtitle
                    ) : (
                        <span className="font-mono text-[11px]">
                            {element.uri ?? element.slug}
                        </span>
                    )}
                </div>
                {showExcerpt && element.excerpt && (
                    <p className="mt-1 line-clamp-2 text-xs leading-relaxed text-ink-secondary">
                        {element.excerpt}
                    </p>
                )}
            </div>

            {/* Actions */}
            {!disabled && (
                <div className="flex shrink-0 items-center gap-1">
                    {onEditSlideout && (
                        <button
                            type="button"
                            onClick={() => onEditSlideout(element)}
                            aria-label={`Edit ${element.title} in slideout`}
                            title="Edit in Slideout"
                            className="inline-flex h-7 w-7 items-center justify-center rounded-sm text-ink-muted transition-colors hover:bg-subtle hover:text-ink cursor-pointer"
                        >
                            <ExternalLink className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />
                        </button>
                    )}
                    {onRemove && (
                        <button
                            type="button"
                            onClick={() => onRemove(element)}
                            aria-label={`Remove ${element.title}`}
                            title="Remove"
                            className="inline-flex h-7 w-7 items-center justify-center rounded-sm text-ink-muted transition-colors hover:bg-subtle hover:text-danger cursor-pointer"
                        >
                            <X className="h-3.5 w-3.5" strokeWidth={1.75} aria-hidden="true" />
                        </button>
                    )}
                </div>
            )}
        </div>
    );
}
