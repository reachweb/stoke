/**
 * Tab-scoped viewport & section-tab preservation across multi-site locale switches.
 *
 * Uses a peek-then-clear lifecycle so React 19 `<StrictMode>` double-invocations on mount
 * always read the exact same snapshot before the post-layout effect clears it.
 */

import type { EntryLocale } from '@/types/blueprint';

const ENTRY_STORAGE_KEY = 'stoke:locale-switch:entry-viewport';
const GLOBAL_STORAGE_KEY = 'stoke:locale-switch:global-viewport';
const SNAPSHOT_TTL_MS = 30_000;

export interface EntryViewportSnapshot {
    token: string;
    collection: string;
    clusterRootId: string;
    targetEntryId: string | null;
    targetSite: string | null;
    activeTab: string;
    canvasScrollTop: number;
    canvasScrollLeft: number;
    inspectorScrollTop: number;
    splitDetailsScrollTop: number;
    windowScrollX: number;
    windowScrollY: number;
    splitPreviewOpen: boolean;
    splitDetailsOpen: boolean;
    focusMode: boolean;
    savedAt: number;
}

export type SaveEntryViewportInput = Omit<EntryViewportSnapshot, 'token' | 'savedAt'>;

export interface GlobalViewportSnapshot {
    token: string;
    handle: string;
    targetSite: string;
    activeTab: string;
    mainScrollTop: number;
    mainScrollLeft: number;
    windowScrollX: number;
    windowScrollY: number;
    savedAt: number;
}

export type SaveGlobalViewportInput = Omit<GlobalViewportSnapshot, 'token' | 'savedAt'>;

let entrySnapshotMemory: EntryViewportSnapshot | null = null;
let globalSnapshotMemory: GlobalViewportSnapshot | null = null;
let tokenCounter = 0;

function nextToken(): string {
    tokenCounter += 1;
    return `${Date.now()}-${tokenCounter}`;
}

function readSessionJson<T>(key: string): T | null {
    if (typeof window === 'undefined') return null;
    try {
        const raw = window.sessionStorage.getItem(key);
        if (!raw) return null;
        return JSON.parse(raw) as T;
    } catch {
        return null;
    }
}

function writeSessionJson(key: string, value: unknown): void {
    if (typeof window === 'undefined') return;
    try {
        window.sessionStorage.setItem(key, JSON.stringify(value));
    } catch {
        // Ignore storage quota or privacy-mode errors.
    }
}

function removeSessionKey(key: string): void {
    if (typeof window === 'undefined') return;
    try {
        window.sessionStorage.removeItem(key);
    } catch {
        // Ignore storage errors.
    }
}

function isFresh(savedAt: number): boolean {
    return Number.isFinite(savedAt) && Date.now() - savedAt >= 0 && Date.now() - savedAt <= SNAPSHOT_TTL_MS;
}

/**
 * Resolves the canonical root entry ID shared across all linked localizations of an entry.
 */
export function resolveEntryClusterRootId(
    entry: { id?: string | null; originId?: string | null },
    locales: readonly EntryLocale[],
    localization?: { originEntryId?: string | null } | null,
): string | null {
    return (
        localization?.originEntryId ??
        entry.originId ??
        locales.find((loc) => loc.isOrigin)?.entryId ??
        entry.id ??
        null
    );
}

export function saveEntryViewportSnapshot(input: SaveEntryViewportInput): EntryViewportSnapshot {
    const snapshot: EntryViewportSnapshot = {
        ...input,
        token: nextToken(),
        savedAt: Date.now(),
    };
    entrySnapshotMemory = snapshot;
    writeSessionJson(ENTRY_STORAGE_KEY, snapshot);
    return snapshot;
}

function readCurrentEntrySnapshot(): EntryViewportSnapshot | null {
    if (entrySnapshotMemory) {
        return entrySnapshotMemory;
    }
    const stored = readSessionJson<EntryViewportSnapshot>(ENTRY_STORAGE_KEY);
    if (stored && typeof stored.token === 'string' && typeof stored.savedAt === 'number') {
        entrySnapshotMemory = stored;
        return stored;
    }
    return null;
}

export function peekEntryViewportSnapshot(match: {
    collection: string;
    clusterRootId: string;
    entryId: string | null;
    site: string;
}): EntryViewportSnapshot | null {
    const snapshot = readCurrentEntrySnapshot();
    if (!snapshot) return null;
    if (!isFresh(snapshot.savedAt)) {
        clearEntryViewportSnapshot();
        return null;
    }
    if (
        snapshot.collection !== match.collection ||
        snapshot.clusterRootId !== match.clusterRootId
    ) {
        return null;
    }
    if (snapshot.targetEntryId !== null && match.entryId !== snapshot.targetEntryId) {
        return null;
    }
    if (snapshot.targetSite !== null && match.site !== snapshot.targetSite) {
        return null;
    }
    return snapshot;
}

export function clearEntryViewportSnapshotIfSame(snapshot: EntryViewportSnapshot): void {
    const current = readCurrentEntrySnapshot();
    if (current && current.token === snapshot.token) {
        clearEntryViewportSnapshot();
    }
}

export function clearEntryViewportSnapshot(): void {
    entrySnapshotMemory = null;
    removeSessionKey(ENTRY_STORAGE_KEY);
}

export function saveGlobalViewportSnapshot(input: SaveGlobalViewportInput): GlobalViewportSnapshot {
    const snapshot: GlobalViewportSnapshot = {
        ...input,
        token: nextToken(),
        savedAt: Date.now(),
    };
    globalSnapshotMemory = snapshot;
    writeSessionJson(GLOBAL_STORAGE_KEY, snapshot);
    return snapshot;
}

function readCurrentGlobalSnapshot(): GlobalViewportSnapshot | null {
    if (globalSnapshotMemory) {
        return globalSnapshotMemory;
    }
    const stored = readSessionJson<GlobalViewportSnapshot>(GLOBAL_STORAGE_KEY);
    if (stored && typeof stored.token === 'string' && typeof stored.savedAt === 'number') {
        globalSnapshotMemory = stored;
        return stored;
    }
    return null;
}

export function peekGlobalViewportSnapshot(match: {
    handle: string;
    site: string;
}): GlobalViewportSnapshot | null {
    const snapshot = readCurrentGlobalSnapshot();
    if (!snapshot) return null;
    if (!isFresh(snapshot.savedAt)) {
        clearGlobalViewportSnapshot();
        return null;
    }
    if (snapshot.handle !== match.handle || snapshot.targetSite !== match.site) {
        return null;
    }
    return snapshot;
}

export function clearGlobalViewportSnapshotIfSame(snapshot: GlobalViewportSnapshot): void {
    const current = readCurrentGlobalSnapshot();
    if (current && current.token === snapshot.token) {
        clearGlobalViewportSnapshot();
    }
}

export function clearGlobalViewportSnapshot(): void {
    globalSnapshotMemory = null;
    removeSessionKey(GLOBAL_STORAGE_KEY);
}
