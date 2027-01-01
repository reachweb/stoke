/**
 * Multi-User Entry Presence Hook (`T5.3`).
 *
 * Subscribes to Laravel Reverb presence channel `cp.entry.{collection}.{id}` via
 * `resources/js/lib/echo.ts` and tracks `here`, `joining`, and `leaving` members.
 *
 * - Degrades silently with zero console errors when Reverb is disabled, offline, or `entryId`
 *   is null (create mode).
 * - Deduplicates presence members by numeric `id` and separates `coEditors` (everyone except
 *   the current signed-in user) from the full `members` roster.
 */

import * as React from 'react';
import {
    useRealtimeEcho,
    useRealtimeStatus,
    type PresenceMember,
    type RealtimeStatus,
} from '@/lib/echo';

export interface EntryPresenceOptions {
    collection: string;
    entryId: string | null | undefined;
    currentUserId: number | null | undefined;
    enabled?: boolean;
}

export interface EntryPresenceState {
    /** All active members on the presence channel (including self when present). */
    members: PresenceMember[];
    /** Co-editors other than the current user (`member.id !== currentUserId`). */
    coEditors: PresenceMember[];
    /** `true` once the presence subscription has successfully received `here`. */
    isConnected: boolean;
    /** Underlying Reverb connection status (`'disabled'` when Reverb is off). */
    realtimeStatus: RealtimeStatus;
    /** Channel name (`cp.entry.{collection}.{id}`) when active, else `null`. */
    channelName: string | null;
}

function normalizePresenceMember(raw: unknown): PresenceMember | null {
    if (!raw || typeof raw !== 'object') {
        return null;
    }
    const record = raw as Record<string, unknown>;
    const rawId = record.id;
    const id =
        typeof rawId === 'number'
            ? rawId
            : typeof rawId === 'string' && /^\d+$/.test(rawId)
              ? Number.parseInt(rawId, 10)
              : NaN;
    if (!Number.isFinite(id)) {
        return null;
    }
    const name = typeof record.name === 'string' && record.name.trim() ? record.name.trim() : `User ${id}`;
    const email = typeof record.email === 'string' ? record.email.trim() : '';
    const initials =
        typeof record.initials === 'string' && record.initials.trim()
            ? record.initials.trim().slice(0, 2).toUpperCase()
            : name
                  .split(/\s+/)
                  .map((part) => part.charAt(0).toUpperCase())
                  .filter(Boolean)
                  .slice(0, 2)
                  .join('') || 'U';

    return { id, name, email, initials };
}

function deduplicateMembers(list: readonly PresenceMember[]): PresenceMember[] {
    const byId = new Map<number, PresenceMember>();
    for (const member of list) {
        byId.set(member.id, member);
    }
    return Array.from(byId.values());
}

/**
 * Joins `presence-cp.entry.{collection}.{entryId}` and tracks live co-editors.
 */
export function useEntryPresence({
    collection,
    entryId,
    currentUserId,
    enabled = true,
}: EntryPresenceOptions): EntryPresenceState {
    const realtimeStatus = useRealtimeStatus();
    const realtimeEcho = useRealtimeEcho();
    const [members, setMembers] = React.useState<PresenceMember[]>([]);
    const [joined, setJoined] = React.useState(false);

    const trimmedCollection = collection.trim();
    const trimmedEntryId = entryId?.trim() ?? '';
    const canJoin =
        enabled &&
        trimmedCollection.length > 0 &&
        trimmedEntryId.length > 0 &&
        !trimmedCollection.includes('.') &&
        !trimmedEntryId.includes('.');
    const channelName = canJoin ? `cp.entry.${trimmedCollection}.${trimmedEntryId}` : null;

    React.useEffect(() => {
        if (!channelName || realtimeStatus === 'disabled') {
            setMembers([]);
            setJoined(false);
            return undefined;
        }

        const echoInstance = realtimeEcho;
        if (!echoInstance) {
            setMembers([]);
            setJoined(false);
            return undefined;
        }

        let active = true;
        try {
            const channel = echoInstance.join(channelName);
            channel
                .here((rawUsers: unknown[]) => {
                    if (!active) return;
                    const normalized = Array.isArray(rawUsers)
                        ? rawUsers
                              .map((u) => normalizePresenceMember(u))
                              .filter((u): u is PresenceMember => u !== null)
                        : [];
                    setMembers(deduplicateMembers(normalized));
                    setJoined(true);
                })
                .joining((rawUser: unknown) => {
                    if (!active) return;
                    const member = normalizePresenceMember(rawUser);
                    if (!member) return;
                    setMembers((prev) => deduplicateMembers([...prev, member]));
                })
                .leaving((rawUser: unknown) => {
                    if (!active) return;
                    const member = normalizePresenceMember(rawUser);
                    if (!member) return;
                    setMembers((prev) => prev.filter((item) => item.id !== member.id));
                })
                .error(() => {
                    if (!active) return;
                    setJoined(false);
                });
        } catch {
            // Silently degrade when Reverb is offline or channel auth is unavailable.
            setMembers([]);
            setJoined(false);
            return undefined;
        }

        return () => {
            active = false;
            setJoined(false);
            setMembers([]);
            try {
                echoInstance.leave(channelName);
            } catch {
                // Ignore cleanup errors during unmount/disconnect.
            }
        };
    }, [channelName, realtimeEcho, realtimeStatus]);

    const coEditors = React.useMemo(() => {
        if (typeof currentUserId !== 'number') {
            return members;
        }
        return members.filter((member) => member.id !== currentUserId);
    }, [currentUserId, members]);

    const isConnected = joined && realtimeStatus !== 'disabled' && realtimeStatus !== 'failed';

    return {
        members,
        coEditors,
        isConnected,
        realtimeStatus,
        channelName,
    };
}
