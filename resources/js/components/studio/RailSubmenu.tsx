import * as React from 'react';
import { Link } from '@inertiajs/react';
import { ChevronDown, ChevronRight, type LucideIcon } from 'lucide-react';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import { cn } from '@/lib/utils';

export interface RailSubmenuItem {
    handle: string;
    title: string;
    count: number;
    href: string;
}

export interface RailSubmenuProps {
    /** Stable key used for DOM ids (`nav-{navKey}`, `nav-{navKey}-sub`). */
    navKey: string;
    label: string;
    /** Label of the row that opens the index (e.g. `All collections`). */
    allLabel: string;
    indexUrl: string;
    icon: LucideIcon;
    items: RailSubmenuItem[];
    /** Whether this section is the active rail section. */
    active: boolean;
    activeHandle?: string;
    variant: 'desktop' | 'collapsed' | 'mobile';
    expanded: boolean;
    onToggle: () => void;
    /** Called when a link is followed (closes the mobile drawer). */
    onNavigate?: () => void;
}

const FOCUS_RING =
    'focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-border-focus';

/**
 * Studio Rail section with child items, shared by Collections and Taxonomies:
 * - `desktop`: row with count, disclosure chevron and indented submenu (`frame:zt9mxoc1nm`, `frame:piw1ezj7qo`)
 * - `collapsed`: 56px icon with a Popover flyout replacing the tooltip (`frame:eig8ud8d67`)
 * - `mobile`: 44px drawer rows with an "All …" child (`frame:vcjv9fcp6i`)
 *
 * Render it only when `items` is not empty; empty sections use the plain rail row.
 */
export function RailSubmenu({
    navKey,
    label,
    allLabel,
    indexUrl,
    icon: Icon,
    items,
    active,
    activeHandle,
    variant,
    expanded,
    onToggle,
    onNavigate,
}: RailSubmenuProps) {
    const [flyoutOpen, setFlyoutOpen] = React.useState(false);
    const mobile = variant === 'mobile';
    const hasActiveChild =
        active && Boolean(activeHandle) && items.some((item) => item.handle === activeHandle);
    const parentActive = active && !hasActiveChild;

    if (variant === 'collapsed') {
        const closeFlyout = () => setFlyoutOpen(false);
        return (
            <li>
                <Popover open={flyoutOpen} onOpenChange={setFlyoutOpen}>
                    <PopoverTrigger asChild>
                        <button
                            type="button"
                            aria-label={label}
                            aria-expanded={flyoutOpen}
                            className={cn(
                                'relative flex h-8 w-full items-center justify-center rounded-sm transition-colors cursor-pointer',
                                FOCUS_RING,
                                active
                                    ? 'bg-accent-soft text-ink font-semibold'
                                    : 'text-ink-secondary hover:bg-interactive-hover hover:text-ink',
                            )}
                        >
                            {active && (
                                <span
                                    className="pointer-events-none absolute -left-2 top-1.5 bottom-1.5 w-[3px] rounded-r-[3px] bg-signal"
                                    aria-hidden="true"
                                />
                            )}
                            <Icon
                                className={cn(
                                    'h-4 w-4 shrink-0',
                                    active ? 'text-signal-strong' : 'text-ink-muted',
                                )}
                                strokeWidth={1.75}
                                aria-hidden="true"
                            />
                        </button>
                    </PopoverTrigger>
                    <PopoverContent
                        side="right"
                        align="start"
                        sideOffset={10}
                        className="w-[216px] rounded-md border border-border bg-elevated px-0 py-1.5 shadow-md"
                    >
                        <div className="px-1.5">
                            <FlyoutLink
                                href={indexUrl}
                                title={allLabel}
                                count={items.length}
                                current={parentActive}
                                emphasized
                                onClick={closeFlyout}
                            />
                        </div>
                        <div className="my-1.5 border-t border-border" role="separator" />
                        <ul className="max-h-[320px] space-y-0.5 overflow-y-auto px-1.5">
                            {items.map((item) => (
                                <li key={item.handle}>
                                    <FlyoutLink
                                        href={item.href}
                                        title={item.title}
                                        count={item.count}
                                        current={active && activeHandle === item.handle}
                                        onClick={closeFlyout}
                                    />
                                </li>
                            ))}
                        </ul>
                    </PopoverContent>
                </Popover>
            </li>
        );
    }

    const submenuId = mobile ? `mobile-nav-${navKey}-sub` : `nav-${navKey}-sub`;
    const DisclosureIcon = expanded ? ChevronDown : ChevronRight;
    // In the expanded mobile drawer, the child "All …" row owns the active coral highlight and
    // `aria-current="page"` so the drawer never displays two simultaneous active rows.
    const parentRowActive = parentActive && (!mobile || !expanded);

    return (
        <li>
            <div
                id={mobile ? undefined : `nav-${navKey}`}
                className={cn(
                    'relative flex items-center transition-colors',
                    mobile ? 'h-11 rounded-md pr-1' : 'h-8 rounded-sm pr-1.5',
                    parentRowActive
                        ? 'bg-accent-soft font-semibold text-ink'
                        : 'font-medium text-ink-secondary hover:bg-interactive-hover hover:text-ink',
                )}
            >
                {parentRowActive && (
                    <span
                        className="pointer-events-none absolute -left-3 top-1.5 bottom-1.5 w-[3px] rounded-r-[3px] bg-signal"
                        aria-hidden="true"
                    />
                )}
                <Link
                    href={indexUrl}
                    onClick={onNavigate}
                    aria-current={parentRowActive ? 'page' : undefined}
                    className={cn(
                        'flex h-full min-w-0 flex-1 items-center rounded-sm',
                        FOCUS_RING,
                        mobile
                            ? 'gap-3 pl-3 pr-2 text-[15px]'
                            : 'gap-2.5 pl-2.5 pr-1.5 text-[13.5px]',
                    )}
                >
                    <Icon
                        className={cn(
                            'shrink-0',
                            mobile ? 'h-[18px] w-[18px]' : 'h-4 w-4',
                            parentRowActive ? 'text-signal-strong' : 'text-ink-muted',
                        )}
                        strokeWidth={1.75}
                        aria-hidden="true"
                    />
                    <span className="truncate">{label}</span>
                    <span
                        className={cn(
                            'ml-auto text-ink-muted tabular-nums',
                            mobile ? 'text-[13px]' : 'text-xs',
                        )}
                    >
                        {items.length}
                    </span>
                </Link>
                {mobile && <span className="h-5 w-px shrink-0 bg-border" aria-hidden="true" />}
                <button
                    type="button"
                    onClick={onToggle}
                    aria-expanded={expanded}
                    aria-controls={submenuId}
                    aria-label={expanded ? `Collapse ${label}` : `Expand ${label}`}
                    className={cn(
                        'grid shrink-0 place-items-center text-ink-secondary transition-colors cursor-pointer',
                        FOCUS_RING,
                        mobile
                            ? 'h-10 w-10 rounded-md hover:bg-subtle hover:text-ink'
                            : 'h-5 w-5 rounded-[5px] bg-ink/[0.06] hover:bg-ink/[0.12] hover:text-ink',
                    )}
                >
                    <DisclosureIcon
                        className={mobile ? 'h-4 w-4' : 'h-3.5 w-3.5'}
                        strokeWidth={1.75}
                        aria-hidden="true"
                    />
                </button>
            </div>

            {expanded && (
                <ul
                    id={submenuId}
                    className={cn(
                        'border-l border-border space-y-0.5',
                        mobile ? 'ml-5 mt-1 mb-1.5 pl-2.5' : 'ml-[17px] mt-1 mb-1.5 pl-2',
                    )}
                >
                    {mobile && (
                        <li>
                            <SubmenuLink
                                href={indexUrl}
                                title={allLabel}
                                current={parentActive}
                                mobile
                                onClick={onNavigate}
                            />
                        </li>
                    )}
                    {items.map((item) => (
                        <li key={item.handle}>
                            <SubmenuLink
                                href={item.href}
                                title={item.title}
                                count={item.count}
                                current={active && activeHandle === item.handle}
                                mobile={mobile}
                                onClick={onNavigate}
                            />
                        </li>
                    ))}
                </ul>
            )}
        </li>
    );
}

function FlyoutLink({
    href,
    title,
    count,
    current,
    emphasized = false,
    onClick,
}: {
    href: string;
    title: string;
    count: number;
    current: boolean;
    emphasized?: boolean;
    onClick: () => void;
}) {
    return (
        <Link
            href={href}
            onClick={onClick}
            aria-current={current ? 'page' : undefined}
            className={cn(
                'relative flex h-8 items-center rounded-sm px-2.5 text-[13px] transition-colors',
                current
                    ? 'bg-accent-soft font-semibold text-ink'
                    : emphasized
                      ? 'font-medium text-ink hover:bg-interactive-hover'
                      : 'text-ink-secondary hover:bg-interactive-hover hover:text-ink',
            )}
        >
            {current && (
                <span
                    className="pointer-events-none absolute -left-1.5 top-1.5 bottom-1.5 w-[3px] rounded-r-[3px] bg-signal"
                    aria-hidden="true"
                />
            )}
            <span className="truncate">{title}</span>
            <span className="ml-auto text-xs text-ink-muted tabular-nums">{count}</span>
        </Link>
    );
}

function SubmenuLink({
    href,
    title,
    count,
    current,
    mobile,
    onClick,
}: {
    href: string;
    title: string;
    count?: number;
    current: boolean;
    mobile: boolean;
    onClick?: () => void;
}) {
    return (
        <Link
            href={href}
            onClick={onClick}
            aria-current={current ? 'page' : undefined}
            className={cn(
                'relative flex items-center transition-colors',
                FOCUS_RING,
                mobile
                    ? 'h-11 rounded-md px-3 text-[14.5px]'
                    : 'h-7 rounded-sm px-2.5 text-[13px]',
                current
                    ? 'bg-accent-soft font-semibold text-ink'
                    : 'text-ink-secondary hover:bg-interactive-hover hover:text-ink',
            )}
        >
            {current && (
                <span
                    className={cn(
                        'pointer-events-none absolute w-[3px] rounded-r-[3px] bg-signal',
                        mobile ? '-left-[11px] top-2 bottom-2' : '-left-[9px] top-1 bottom-1',
                    )}
                    aria-hidden="true"
                />
            )}
            <span className="truncate">{title}</span>
            {count !== undefined && (
                <span
                    className={cn(
                        'ml-auto text-ink-muted tabular-nums',
                        mobile ? 'text-[13px]' : 'text-xs',
                    )}
                >
                    {count}
                </span>
            )}
        </Link>
    );
}
