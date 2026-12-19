/**
 * Multi-User Entry Presence Avatar Stack & Live Co-Editor Banner (`T5.3`).
 *
 * Matches Paraframe `frame:5gdd8s0umz` strictly using Stoke's 3-layer CSS tokens
 * (zero hardcoded hex literals):
 * - `PresenceAvatarStack`: overlapping 26px circular initials avatars with 2px surface rings
 *   sitting directly beside the Entry status chip in the top bar.
 * - `PresenceBanner`: calm inline `bg-subtle` strip directly below the top bar
 *   with a small emerald live dot (`bg-published`) announcing active co-editors.
 */

import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import type { PresenceMember } from '@/lib/echo';
import { cn } from '@/lib/utils';

const AVATAR_TONES = [
    'bg-ink text-surface',
    'bg-subtle text-ink-secondary',
    'bg-accent-soft text-accent',
] as const;

export interface PresenceAvatarStackProps {
    members: readonly PresenceMember[];
    maxVisible?: number;
    className?: string;
}

/**
 * Overlapping 26px circular initials avatar stack for active co-editors (`frame:5gdd8s0umz`).
 */
export function PresenceAvatarStack({
    members,
    maxVisible = 3,
    className,
}: PresenceAvatarStackProps) {
    if (members.length === 0) {
        return null;
    }

    const visible = members.slice(0, maxVisible);
    const overflow = Math.max(0, members.length - visible.length);

    return (
        <div
            data-testid="presence-avatar-stack"
            role="group"
            aria-label={`${members.length} active ${members.length === 1 ? 'co-editor' : 'co-editors'}`}
            className={cn('inline-flex shrink-0 items-center', className)}
        >
            {visible.map((member, index) => (
                <Tooltip key={member.id}>
                    <TooltipTrigger asChild>
                        <span
                            tabIndex={0}
                            aria-label={`${member.name} is viewing this entry`}
                            className={cn(
                                'grid h-[26px] w-[26px] shrink-0 select-none place-items-center rounded-full text-[10px] font-semibold tracking-[0.2px] ring-2 ring-surface',
                                index > 0 && '-ml-1.5',
                                AVATAR_TONES[index % AVATAR_TONES.length],
                            )}
                        >
                            {member.initials}
                        </span>
                    </TooltipTrigger>
                    <TooltipContent side="bottom" className="text-xs">
                        <div className="font-medium">{member.name}</div>
                        {member.email && (
                            <div className="font-mono text-[11px] opacity-75">{member.email}</div>
                        )}
                    </TooltipContent>
                </Tooltip>
            ))}

            {overflow > 0 && (
                <span
                    aria-label={`${overflow} more ${overflow === 1 ? 'co-editor' : 'co-editors'}`}
                    className="-ml-1.5 grid h-[26px] w-[26px] shrink-0 select-none place-items-center rounded-full border border-border bg-subtle text-[10px] font-semibold text-ink-secondary ring-2 ring-surface tabular-nums"
                >
                    +{overflow}
                </span>
            )}
        </div>
    );
}

export interface PresenceBannerProps {
    coEditors: readonly PresenceMember[];
    isConnected?: boolean;
    className?: string;
}

function formatCoEditorsSentence(coEditors: readonly PresenceMember[]): string {
    if (coEditors.length === 1) {
        return `${coEditors[0].name} is also editing this entry`;
    }
    if (coEditors.length === 2) {
        return `${coEditors[0].name} and ${coEditors[1].name} are also editing this entry`;
    }
    const others = coEditors.length - 1;
    return `${coEditors[0].name} and ${others} others are also editing this entry`;
}

/**
 * Calm inline live presence strip directly below the top bar (`frame:5gdd8s0umz`).
 */
export function PresenceBanner({
    coEditors,
    isConnected = true,
    className,
}: PresenceBannerProps) {
    if (coEditors.length === 0) {
        return null;
    }

    const lead = formatCoEditorsSentence(coEditors);

    return (
        <div
            role="status"
            aria-live="polite"
            data-testid="presence-banner"
            className={cn(
                'flex shrink-0 items-center gap-2 border-b border-border bg-subtle px-4 py-1.5 text-xs text-ink-secondary lg:px-5',
                className,
            )}
        >
            <span
                className={cn(
                    'h-1.5 w-1.5 shrink-0 rounded-full',
                    isConnected ? 'bg-published' : 'bg-draft',
                )}
                aria-hidden="true"
            />
            <span className="truncate">
                <strong className="font-medium text-ink">{coEditors[0].name}</strong>
                {coEditors.length === 1
                    ? ' is also editing this entry'
                    : coEditors.length === 2
                      ? ` and ${coEditors[1].name} are also editing this entry`
                      : ` and ${coEditors.length - 1} others are also editing this entry`}
                {' — '}
                {isConnected ? 'live presence connected' : 'presence reconnecting…'}
            </span>
            <span className="sr-only">{lead}</span>
        </div>
    );
}
