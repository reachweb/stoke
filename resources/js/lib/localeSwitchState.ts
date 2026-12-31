/**
 * Tab-scoped viewport & section-tab preservation across multi-site locale switches.
 *
 * Uses a peek-then-clear lifecycle so React 19 `<StrictMode>` double-invocations on mount
 * always read the exact same snapshot before the post-layout effect clears it.
 */

import type {
    Method,
    PreserveStateOption,
    RequestPayload,
    VisitOptions,
} from '@inertiajs/core';
import { router } from '@inertiajs/react';
import type * as React from 'react';
import type { EntryLocale } from '@/types/blueprint';

const ENTRY_STORAGE_KEY = 'stoke:locale-switch:entry-viewport';
const GLOBAL_STORAGE_KEY = 'stoke:locale-switch:global-viewport';
const SNAPSHOT_TTL_MS = 30_000;

interface BaseViewportSnapshot {
    token: string;
    savedAt: number;
}

export interface EntryViewportSnapshot extends BaseViewportSnapshot {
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
}

export type SaveEntryViewportInput = Omit<EntryViewportSnapshot, 'token' | 'savedAt'>;

export interface GlobalViewportSnapshot extends BaseViewportSnapshot {
    handle: string;
    targetSite: string;
    activeTab: string;
    mainScrollTop: number;
    mainScrollLeft: number;
    windowScrollX: number;
    windowScrollY: number;
}

export type SaveGlobalViewportInput = Omit<GlobalViewportSnapshot, 'token' | 'savedAt'>;

export interface CapturedPendingVisit {
    url: string;
    method: Method;
    data?: RequestPayload;
    preserveScroll?: PreserveStateOption;
    preserveState?: PreserveStateOption;
}

let tokenCounter = 0;

function nextToken(): string {
    tokenCounter += 1;
    return `${Date.now()}-${tokenCounter}`;
}

function isFiniteNumber(value: unknown): value is number {
    return typeof value === 'number' && Number.isFinite(value);
}

function isNullableString(value: unknown): value is string | null {
    return value === null || typeof value === 'string';
}

function isRecord(value: unknown): value is Record<string, unknown> {
    return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function readSessionJson(key: string): unknown {
    if (typeof window === 'undefined') return null;
    try {
        const raw = window.sessionStorage.getItem(key);
        if (!raw) return null;
        return JSON.parse(raw) as unknown;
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
    const age = Date.now() - savedAt;
    return Number.isFinite(savedAt) && age >= 0 && age <= SNAPSHOT_TTL_MS;
}

function createViewportSnapshotStore<T extends BaseViewportSnapshot>(
    storageKey: string,
    isValid: (raw: unknown) => raw is T,
) {
    let memory: T | null = null;

    const clear = (): void => {
        memory = null;
        removeSessionKey(storageKey);
    };

    const readCurrent = (): T | null => {
        if (memory) {
            return memory;
        }
        const stored = readSessionJson(storageKey);
        if (stored === null) {
            return null;
        }
        if (isValid(stored)) {
            memory = stored;
            return stored;
        }
        // Discard malformed or outdated payloads cleanly.
        clear();
        return null;
    };

    const save = (input: Omit<T, 'token' | 'savedAt'>): T => {
        const snapshot = {
            ...input,
            token: nextToken(),
            savedAt: Date.now(),
        } as T;
        memory = snapshot;
        writeSessionJson(storageKey, snapshot);
        return snapshot;
    };

    const peek = (matches: (snapshot: T) => boolean): T | null => {
        const snapshot = readCurrent();
        if (!snapshot) return null;
        if (!isFresh(snapshot.savedAt)) {
            clear();
            return null;
        }
        return matches(snapshot) ? snapshot : null;
    };

    const clearIfSame = (snapshot: T): void => {
        const current = readCurrent();
        if (current && current.token === snapshot.token) {
            clear();
        }
    };

    return { save, peek, clear, clearIfSame };
}

function isValidEntrySnapshot(raw: unknown): raw is EntryViewportSnapshot {
    if (!isRecord(raw)) return false;
    return (
        typeof raw.token === 'string' &&
        isFiniteNumber(raw.savedAt) &&
        typeof raw.collection === 'string' &&
        typeof raw.clusterRootId === 'string' &&
        isNullableString(raw.targetEntryId) &&
        isNullableString(raw.targetSite) &&
        typeof raw.activeTab === 'string' &&
        isFiniteNumber(raw.canvasScrollTop) &&
        isFiniteNumber(raw.canvasScrollLeft) &&
        isFiniteNumber(raw.inspectorScrollTop) &&
        isFiniteNumber(raw.splitDetailsScrollTop) &&
        isFiniteNumber(raw.windowScrollX) &&
        isFiniteNumber(raw.windowScrollY) &&
        typeof raw.splitPreviewOpen === 'boolean' &&
        typeof raw.splitDetailsOpen === 'boolean' &&
        typeof raw.focusMode === 'boolean'
    );
}

function isValidGlobalSnapshot(raw: unknown): raw is GlobalViewportSnapshot {
    if (!isRecord(raw)) return false;
    return (
        typeof raw.token === 'string' &&
        isFiniteNumber(raw.savedAt) &&
        typeof raw.handle === 'string' &&
        typeof raw.targetSite === 'string' &&
        typeof raw.activeTab === 'string' &&
        isFiniteNumber(raw.mainScrollTop) &&
        isFiniteNumber(raw.mainScrollLeft) &&
        isFiniteNumber(raw.windowScrollX) &&
        isFiniteNumber(raw.windowScrollY)
    );
}

const entryStore = createViewportSnapshotStore(ENTRY_STORAGE_KEY, isValidEntrySnapshot);
const globalStore = createViewportSnapshotStore(GLOBAL_STORAGE_KEY, isValidGlobalSnapshot);

/**
 * Returns true for unmodified left-button clicks that Inertia will intercept in-tab
 * (ignoring middle-click, Cmd/Ctrl/Shift/Alt-click, or already-prevented events).
 */
export function isPlainPrimaryClick(event: React.MouseEvent): boolean {
    return (
        !event.defaultPrevented &&
        event.button === 0 &&
        !event.metaKey &&
        !event.ctrlKey &&
        !event.shiftKey &&
        !event.altKey
    );
}

/**
 * Captures an Inertia `before`-event visit with its HTTP method, payload, and scroll/state
 * options so the unsaved-changes leave dialog can replay both GET navigations and POST actions
 * (such as `POST /cp/sites/switch`) faithfully.
 */
export function capturePendingInertiaVisit(visit: {
    url: URL;
    method?: Method;
    data?: RequestPayload;
    preserveScroll?: PreserveStateOption;
    preserveState?: PreserveStateOption;
}): CapturedPendingVisit {
    const method = visit.method ?? 'get';
    return {
        url: visit.url.toString(),
        method,
        data: method === 'get' ? undefined : visit.data,
        preserveScroll: visit.preserveScroll,
        preserveState: visit.preserveState,
    };
}

export function replayPendingInertiaVisit(
    pending: CapturedPendingVisit,
    onFinish: () => void,
): void {
    const options: VisitOptions = { onFinish };
    if (pending.method !== 'get') {
        options.method = pending.method;
        if (pending.data !== undefined) {
            options.data = pending.data;
        }
    }
    if (pending.preserveScroll !== undefined && pending.preserveScroll !== false) {
        options.preserveScroll = pending.preserveScroll;
    }
    if (pending.preserveState !== undefined) {
        options.preserveState = pending.preserveState;
    }
    router.visit(pending.url, options);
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
    return entryStore.save(input);
}

export function peekEntryViewportSnapshot(match: {
    collection: string;
    clusterRootId: string;
    entryId: string | null;
    site: string;
}): EntryViewportSnapshot | null {
    return entryStore.peek(
        (snapshot) =>
            snapshot.collection === match.collection &&
            snapshot.clusterRootId === match.clusterRootId &&
            (snapshot.targetEntryId === null || match.entryId === snapshot.targetEntryId) &&
            (snapshot.targetSite === null || match.site === snapshot.targetSite),
    );
}

export function clearEntryViewportSnapshotIfSame(snapshot: EntryViewportSnapshot): void {
    entryStore.clearIfSame(snapshot);
}

export function clearEntryViewportSnapshot(): void {
    entryStore.clear();
}

export function saveGlobalViewportSnapshot(input: SaveGlobalViewportInput): GlobalViewportSnapshot {
    return globalStore.save(input);
}

export function peekGlobalViewportSnapshot(match: {
    handle: string;
    site: string;
}): GlobalViewportSnapshot | null {
    return globalStore.peek(
        (snapshot) => snapshot.handle === match.handle && snapshot.targetSite === match.site,
    );
}

export function clearGlobalViewportSnapshotIfSame(snapshot: GlobalViewportSnapshot): void {
    globalStore.clearIfSame(snapshot);
}

export function clearGlobalViewportSnapshot(): void {
    globalStore.clear();
}
