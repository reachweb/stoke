import { useEffect, useRef } from 'react';
import { toast } from 'sonner';

export interface SaveScopeRegistration {
    scopeId: string;
    /** Main editors register at `0`; stacked SlideoutDrawers register at `10 + depth`. */
    priority: number;
    isDirty: () => boolean;
    isSaving: () => boolean;
    onSave: () => void | Promise<void>;
}

interface InternalSaveScope extends SaveScopeRegistration {
    seq: number;
}

const saveScopes = new Map<string, InternalSaveScope>();
let nextScopeSeq = 1;
let globalSaveListenerAttached = false;

function isEditableElement(target: EventTarget | null): boolean {
    if (!(target instanceof HTMLElement)) {
        return false;
    }
    const tag = target.tagName;
    if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') {
        return true;
    }
    if (target.isContentEditable) {
        return true;
    }
    return Boolean(target.closest('[contenteditable="true"], [role="textbox"]'));
}

function getActiveSaveScope(): InternalSaveScope | null {
    let winner: InternalSaveScope | null = null;
    for (const scope of saveScopes.values()) {
        if (
            !winner ||
            scope.priority > winner.priority ||
            (scope.priority === winner.priority && scope.seq > winner.seq)
        ) {
            winner = scope;
        }
    }
    return winner;
}

/**
 * Dispatches a `Cmd+S` / `Ctrl+S` save action strictly to the highest-priority mounted scope
 * (tie-breaking by LIFO registration order, per `R4.1 §5.4`).
 *
 * Returns `true` if a save scope was mounted and handled the shortcut.
 */
export function dispatchSaveShortcut(): boolean {
    const winner = getActiveSaveScope();
    if (!winner) {
        return false;
    }

    if (winner.isSaving()) {
        return true;
    }

    if (!winner.isDirty()) {
        toast('All changes saved');
        return true;
    }

    void winner.onSave();
    return true;
}

function handleGlobalSaveKeydown(event: KeyboardEvent): void {
    if (
        (event.metaKey || event.ctrlKey) &&
        !event.altKey &&
        !event.shiftKey &&
        event.key.toLowerCase() === 's'
    ) {
        if (saveScopes.size === 0) {
            return;
        }
        // Always suppress browser "Save Page As..." when any editor/slideout scope is mounted,
        // even when focus is inside an <input>, <textarea>, or TipTap contenteditable.
        event.preventDefault();
        event.stopPropagation();
        dispatchSaveShortcut();
    }
}

function syncGlobalSaveListener(): void {
    if (typeof window === 'undefined') {
        return;
    }
    if (saveScopes.size > 0 && !globalSaveListenerAttached) {
        window.addEventListener('keydown', handleGlobalSaveKeydown, true);
        globalSaveListenerAttached = true;
    } else if (saveScopes.size === 0 && globalSaveListenerAttached) {
        window.removeEventListener('keydown', handleGlobalSaveKeydown, true);
        globalSaveListenerAttached = false;
    }
}

/**
 * Imperatively register a save scope in the global LIFO `SaveScopeRegistry`.
 * Returns a cleanup unregister function.
 */
export function registerSaveScope(registration: SaveScopeRegistration): () => void {
    const entry: InternalSaveScope = {
        ...registration,
        seq: nextScopeSeq++,
    };
    saveScopes.set(registration.scopeId, entry);
    syncGlobalSaveListener();

    return () => {
        const existing = saveScopes.get(registration.scopeId);
        if (existing && existing.seq === entry.seq) {
            saveScopes.delete(registration.scopeId);
            syncGlobalSaveListener();
        }
    };
}

/**
 * Returns `true` if any currently mounted editor or slideout save scope has unsaved changes.
 */
export function hasAnyDirtySaveScope(): boolean {
    for (const scope of saveScopes.values()) {
        if (scope.isDirty()) {
            return true;
        }
    }
    return false;
}

/**
 * Test helper resetting the global save scope registry cleanly between Vitest cases.
 */
export function resetSaveScopeRegistryForTest(): void {
    saveScopes.clear();
    nextScopeSeq = 1;
    syncGlobalSaveListener();
}

export interface UseSaveScopeOptions {
    scopeId: string;
    priority?: number;
    isDirty: boolean;
    isSaving?: boolean;
    enabled?: boolean;
    onSave: () => void | Promise<void>;
}

/**
 * React hook registering a main editor (`priority: 0`) or stacked SlideoutDrawer
 * (`priority: 10 + depth`) with the LIFO `Cmd+S` / `Ctrl+S` save registry (`R4.1 §5.4`).
 */
export function useSaveScope({
    scopeId,
    priority = 0,
    isDirty,
    isSaving = false,
    enabled = true,
    onSave,
}: UseSaveScopeOptions): void {
    const stateRef = useRef({ isDirty, isSaving, onSave });
    stateRef.current = { isDirty, isSaving, onSave };

    useEffect(() => {
        if (!enabled) {
            return;
        }
        return registerSaveScope({
            scopeId,
            priority,
            isDirty: () => stateRef.current.isDirty,
            isSaving: () => stateRef.current.isSaving,
            onSave: () => stateRef.current.onSave(),
        });
    }, [scopeId, priority, enabled]);
}

let suspendSeq = 0;

/** Makes `Cmd+S` do nothing while `active`, e.g. behind an open delete confirmation. */
export function useSuspendSaveShortcut(active: boolean): void {
    useEffect(() => {
        if (!active) return;
        return registerSaveScope({
            scopeId: `suspended-${suspendSeq++}`,
            priority: Number.MAX_SAFE_INTEGER,
            isDirty: () => false,
            // A scope that is already saving swallows the shortcut silently.
            isSaving: () => true,
            onSave: () => {},
        });
    }, [active]);
}

export interface StudioHotkeysHandlers {
    onOpenCommandPalette?: () => void;
    onTogglePreview?: () => void;
    onToggleInspector?: () => void;
    onToggleFocusMode?: () => void;
    onToggleAiStudio?: () => void;
    onGoToCollections?: () => void;
    onGoToHome?: () => void;
    onGoToInbox?: () => void;
    enabled?: boolean;
}

const CHORD_TIMEOUT_MS = 900;

/**
 * Global Control Panel keyboard shortcut registry (`T4.4`):
 * - `Cmd+K` / `Ctrl+K` — Toggle Command Palette (fires everywhere)
 * - `Cmd+Shift+P` / `Ctrl+Shift+P` — Toggle Live Preview
 * - `Cmd+\` / `Ctrl+\` — Toggle Meta Inspector
 * - `G then C` — Jump to Collections (ignored while typing in form controls)
 * - `G then H` — Jump to Home
 * - `G then I` — Jump to AI / MCP Inbox
 */
export function useHotkeys(handlers: StudioHotkeysHandlers): void {
    const handlersRef = useRef(handlers);
    handlersRef.current = handlers;

    useEffect(() => {
        if (typeof window === 'undefined' || handlers.enabled === false) {
            return;
        }

        let chordPrefix: string | null = null;
        let chordTimer: ReturnType<typeof setTimeout> | null = null;

        const clearChord = (): void => {
            chordPrefix = null;
            if (chordTimer) {
                clearTimeout(chordTimer);
                chordTimer = null;
            }
        };

        const onKeyDown = (event: KeyboardEvent): void => {
            const current = handlersRef.current;
            const mod = event.metaKey || event.ctrlKey;
            const key = event.key.toLowerCase();

            // Cmd+K / Ctrl+K — Command Palette (active even inside inputs)
            if (mod && !event.altKey && !event.shiftKey && key === 'k') {
                if (current.onOpenCommandPalette) {
                    event.preventDefault();
                    clearChord();
                    current.onOpenCommandPalette();
                }
                return;
            }

            // Cmd+Shift+P / Ctrl+Shift+P — Toggle Live Preview
            if (mod && event.shiftKey && !event.altKey && key === 'p') {
                if (current.onTogglePreview) {
                    event.preventDefault();
                    clearChord();
                    current.onTogglePreview();
                }
                return;
            }

            // Cmd+\ / Ctrl+\ — Toggle Meta Inspector
            if (mod && !event.altKey && !event.shiftKey && event.key === '\\') {
                if (current.onToggleInspector) {
                    event.preventDefault();
                    clearChord();
                    current.onToggleInspector();
                }
                return;
            }

            // Cmd+. / Ctrl+. — Toggle Focus Mode (`frame:8b0s8m1xx1`)
            if (mod && !event.altKey && !event.shiftKey && event.key === '.') {
                if (current.onToggleFocusMode) {
                    event.preventDefault();
                    clearChord();
                    current.onToggleFocusMode();
                }
                return;
            }

            // Cmd+J / Ctrl+J — Toggle AI Studio Slideout (`frame:xe05r5do3d`)
            if (mod && !event.altKey && !event.shiftKey && key === 'j') {
                if (current.onToggleAiStudio) {
                    event.preventDefault();
                    clearChord();
                    current.onToggleAiStudio();
                }
                return;
            }

            // Two-key navigation chords (`G then C`, `G then H`, `G then I`)
            if (mod || event.altKey || isEditableElement(event.target)) {
                clearChord();
                return;
            }

            if (chordPrefix === 'g') {
                clearChord();
                if (key === 'c' && current.onGoToCollections) {
                    event.preventDefault();
                    current.onGoToCollections();
                } else if (key === 'h' && current.onGoToHome) {
                    event.preventDefault();
                    current.onGoToHome();
                } else if (key === 'i' && current.onGoToInbox) {
                    event.preventDefault();
                    current.onGoToInbox();
                }
                return;
            }

            if (!event.shiftKey && key === 'g') {
                chordPrefix = 'g';
                if (chordTimer) {
                    clearTimeout(chordTimer);
                }
                chordTimer = setTimeout(clearChord, CHORD_TIMEOUT_MS);
            }
        };

        window.addEventListener('keydown', onKeyDown);
        return () => {
            clearChord();
            window.removeEventListener('keydown', onKeyDown);
        };
    }, [handlers.enabled]);
}
