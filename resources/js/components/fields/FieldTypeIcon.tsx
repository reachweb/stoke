import { iconForFieldset, iconForFieldType } from '@/lib/fieldTypeIcon';
import { cn } from '@/lib/utils';

/** Decorative fieldtype icon; always sits beside a text label, so it is hidden from assistive tech. */
export function FieldTypeIcon({ type, className }: { type: string; className?: string }) {
    const Icon = iconForFieldType(type);
    return (
        <Icon
            data-fieldtype-icon={type}
            className={cn('h-3.5 w-3.5 shrink-0 text-ink-muted', className)}
            strokeWidth={1.75}
            aria-hidden="true"
        />
    );
}

/** Decorative icon for a reusable fieldset (`import: <handle>`). */
export function FieldsetIcon({
    handle,
    icon,
    className,
}: {
    handle: string;
    /** The fieldset's own `icon:` from YAML, when set. */
    icon?: string | null;
    className?: string;
}) {
    const Icon = iconForFieldset(handle, icon);
    return (
        <Icon
            data-fieldset-icon={handle}
            className={cn('h-3.5 w-3.5 shrink-0 text-ink-muted', className)}
            strokeWidth={1.75}
            aria-hidden="true"
        />
    );
}
