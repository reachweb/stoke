import { Archive, CheckCircle2, CircleDashed, Clock, Eye } from 'lucide-react';
import { AiIcon } from '@/components/icons/AiIcon';
import { cn } from '@/lib/utils';

export type EntryStatusValue = 'published' | 'draft' | 'in_review' | 'scheduled' | 'archived';

interface StatusMeta {
    label: string;
    icon: typeof CheckCircle2;
    colorClass: string;
    pillClass: string;
}

const STATUS_META: Record<EntryStatusValue, StatusMeta> = {
    published: {
        label: 'Published',
        icon: CheckCircle2,
        colorClass: 'text-published',
        pillClass: 'border-published/25 bg-published-soft text-published',
    },
    draft: {
        label: 'Draft',
        icon: CircleDashed,
        colorClass: 'text-draft',
        pillClass: 'border-warning-border bg-warning-soft text-draft',
    },
    in_review: {
        label: 'In Review',
        icon: Eye,
        colorClass: 'text-review',
        pillClass: 'border-warning-border bg-warning-soft text-review',
    },
    scheduled: {
        label: 'Scheduled',
        icon: Clock,
        colorClass: 'text-scheduled',
        pillClass: 'border-scheduled/25 bg-scheduled-soft text-scheduled',
    },
    archived: {
        label: 'Archived',
        icon: Archive,
        colorClass: 'text-ink-muted',
        pillClass: 'border-border bg-subtle text-ink-muted',
    },
};

export interface StatusChipProps {
    status: EntryStatusValue | string;
    bordered?: boolean;
    variant?: 'plain' | 'pill';
    size?: 'sm' | 'default';
    className?: string;
}

/**
 * Locked Paraframe Design Guide status indicator: status is NEVER color alone
 * (always icon + label). Published = emerald check-circle, Draft = amber dashed circle,
 * In Review = amber eye icon (Violet is reserved strictly for AI/MCP), Scheduled = indigo clock.
 */
export function StatusChip({
    status,
    bordered = false,
    variant = 'plain',
    size = 'default',
    className,
}: StatusChipProps) {
    const normalized = (status in STATUS_META ? status : 'draft') as EntryStatusValue;
    const meta = STATUS_META[normalized];
    const Icon = meta.icon;

    return (
        <span
            className={cn(
                'inline-flex items-center font-medium whitespace-nowrap',
                size === 'sm' ? 'gap-1 text-xs' : 'gap-1.5 text-[12.5px]',
                variant === 'pill'
                    ? cn('h-[22px] rounded-sm border px-2 text-xs', meta.pillClass)
                    : cn(
                          bordered && 'h-5 rounded-sm border border-border bg-surface px-1.5',
                          meta.colorClass,
                      ),
                className,
            )}
        >
            <Icon
                className={cn('shrink-0', size === 'sm' || variant === 'pill' ? 'h-3 w-3' : 'h-3.5 w-3.5')}
                strokeWidth={1.75}
                aria-hidden="true"
            />
            <span>{meta.label}</span>
        </span>
    );
}

export interface McpBadgeProps {
    label?: string;
    className?: string;
}

/**
 * AI / MCP origin indicator — the ONLY semantic surface allowed to use AI Violet (`--status-ai`).
 */
export function McpBadge({ label = 'MCP Draft', className }: McpBadgeProps) {
    return (
        <span
            className={cn(
                'inline-flex h-[22px] items-center gap-[5px] rounded-sm border border-ai-border bg-ai-soft px-2 text-xs font-medium whitespace-nowrap text-ai',
                className,
            )}
        >
            <AiIcon className="h-3 w-3 shrink-0" strokeWidth={1.75} aria-hidden="true" />
            <span>{label}</span>
        </span>
    );
}
