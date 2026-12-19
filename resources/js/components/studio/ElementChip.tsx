import { ExternalLink, FileText, MoreHorizontal, Pencil, Trash2, X } from 'lucide-react';
import {
    DropdownMenu,
    DropdownMenuContent,
    DropdownMenuItem,
    DropdownMenuSeparator,
    DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import { cn } from '@/lib/utils';
import type { ElementSummary } from '@/types/blueprint';

const STATUS_DOT_CLASS: Record<string, { dot: string; label: string }> = {
    published: { dot: 'bg-published', label: 'Published' },
    draft: { dot: 'bg-draft', label: 'Draft' },
    in_review: { dot: 'bg-review', label: 'In Review' },
    scheduled: { dot: 'bg-scheduled', label: 'Scheduled' },
    archived: { dot: 'bg-ink-muted', label: 'Archived' },
};

export interface ElementChipProps {
    element: ElementSummary;
    onEditSlideout?: (element: ElementSummary) => void;
    onRemove?: (element: ElementSummary) => void;
    disabled?: boolean;
    className?: string;
}

/**
 * Craft CMS 5-inspired compact relation chip (`T4.7`):
 * - Subtle blueprint icon badge + semantic status dot (with screen-reader label)
 * - Truncated entry title + quick Edit-in-Slideout / Remove / overflow menu
 */
export function ElementChip({
    element,
    onEditSlideout,
    onRemove,
    disabled = false,
    className,
}: ElementChipProps) {
    const statusInfo = STATUS_DOT_CLASS[element.status] ?? STATUS_DOT_CLASS.draft;

    return (
        <div
            className={cn(
                'inline-flex max-w-full items-center gap-1.5 rounded-sm border border-border bg-surface pl-1.5 pr-1 py-0.5 text-[12.5px] text-ink shadow-sm transition-colors hover:border-border-strong',
                disabled && 'opacity-60',
                className,
            )}
        >
            <span
                className="relative grid h-5 w-5 shrink-0 place-items-center rounded-[4px] border border-border bg-subtle text-ink-secondary"
                aria-hidden="true"
            >
                {element.avatarUrl ? (
                    <img
                        src={element.avatarUrl}
                        alt=""
                        className="h-full w-full rounded-[4px] object-cover"
                    />
                ) : (
                    <FileText className="h-3 w-3" strokeWidth={1.75} />
                )}
            </span>

            <span
                className={cn('h-1.5 w-1.5 shrink-0 rounded-full', statusInfo.dot)}
                title={statusInfo.label}
                aria-label={`Status: ${statusInfo.label}`}
            />

            {onEditSlideout && !disabled ? (
                <button
                    type="button"
                    onClick={() => onEditSlideout(element)}
                    className="max-w-[200px] truncate font-medium text-ink underline-offset-2 transition-colors hover:underline hover:decoration-signal-strong cursor-pointer"
                    title={`Edit ${element.title} in slideout`}
                >
                    {element.title}
                </button>
            ) : (
                <span className="max-w-[200px] truncate font-medium text-ink">
                    {element.title}
                </span>
            )}

            {!disabled && (onEditSlideout || onRemove) && (
                <div className="ml-0.5 flex items-center gap-0.5">
                    {onEditSlideout && (
                        <DropdownMenu>
                            <DropdownMenuTrigger asChild>
                                <button
                                    type="button"
                                    aria-label={`Actions for ${element.title}`}
                                    className="inline-flex h-5 w-5 items-center justify-center rounded-[4px] text-ink-muted transition-colors hover:bg-subtle hover:text-ink cursor-pointer"
                                >
                                    <MoreHorizontal className="h-3 w-3" aria-hidden="true" />
                                </button>
                            </DropdownMenuTrigger>
                            <DropdownMenuContent align="end" className="w-44">
                                <DropdownMenuItem
                                    onSelect={() => onEditSlideout(element)}
                                    className="gap-2"
                                >
                                    <Pencil className="h-3.5 w-3.5 text-ink-muted" aria-hidden="true" />
                                    <span>Edit in Slideout</span>
                                </DropdownMenuItem>
                                {element.editUrl.startsWith('/') &&
                                    !element.editUrl.startsWith('//') && (
                                        <DropdownMenuItem asChild className="gap-2">
                                            <a
                                                href={element.editUrl}
                                                target="_blank"
                                                rel="noopener noreferrer"
                                            >
                                                <ExternalLink
                                                    className="h-3.5 w-3.5 text-ink-muted"
                                                    aria-hidden="true"
                                                />
                                                <span>Open full editor</span>
                                            </a>
                                        </DropdownMenuItem>
                                    )}
                                {onRemove && (
                                    <>
                                        <DropdownMenuSeparator />
                                        <DropdownMenuItem
                                            destructive
                                            onSelect={() => onRemove(element)}
                                            className="gap-2"
                                        >
                                            <Trash2 className="h-3.5 w-3.5" aria-hidden="true" />
                                            <span>Remove</span>
                                        </DropdownMenuItem>
                                    </>
                                )}
                            </DropdownMenuContent>
                        </DropdownMenu>
                    )}

                    {onRemove && (
                        <button
                            type="button"
                            onClick={() => onRemove(element)}
                            aria-label={`Remove ${element.title}`}
                            className="inline-flex h-5 w-5 items-center justify-center rounded-[4px] text-ink-muted transition-colors hover:bg-subtle hover:text-ink cursor-pointer"
                        >
                            <X className="h-3 w-3" strokeWidth={2} aria-hidden="true" />
                        </button>
                    )}
                </div>
            )}
        </div>
    );
}
