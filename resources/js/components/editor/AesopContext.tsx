import { createContext, useContext } from 'react';
import type { FieldRenderContext } from '@/components/fields/types';
import type { ResolvedBlockDef, ResolvedFieldDef } from '@/types/blueprint';

export interface AesopEditorContextValue {
    /** Canonical RHF dot path of the owning Aesop field (e.g. `data.body`). */
    fieldPath: string;
    /** Base DOM ID prefix for nested set inputs. */
    fieldId: string;
    /** Allowed inline block schemas indexed by handle. */
    blocksByHandle: ReadonlyMap<string, ResolvedBlockDef>;
    /** Root entry/global `data` map for `"root.*"` `show_when` evaluation. */
    rootData: Record<string, unknown>;
    /** Parent `FieldRenderContext` (relations, slideout opener, color presets). */
    fieldContext?: FieldRenderContext;
    /** Disables all inline set inputs and controls. */
    disabled?: boolean;
    /** Reads RHF / server validation error message at a dot-notation path. */
    getErrorAtPath?: (path: string) => string | undefined;
    /** Imperative expand signal sent by Split-Screen Click-to-Edit when jumping to a collapsed set. */
    expandRequest?: { blockId: string; seq: number } | null;
}

const AesopEditorContext = createContext<AesopEditorContextValue>({
    fieldPath: 'data.body',
    fieldId: 'aesop',
    blocksByHandle: new Map(),
    rootData: {},
});

export const AesopEditorProvider = AesopEditorContext.Provider;

export function useAesopEditorContext(): AesopEditorContextValue {
    return useContext(AesopEditorContext);
}

/**
 * Recursively checks whether any nested field under `prefix` has an active RHF/server error
 * (used to auto-expand collapsed inline sets and Replicator block cards on validation failure).
 */
export function hasAnyNestedError(
    fields: readonly ResolvedFieldDef[],
    prefix: string,
    getErrorAtPath?: (path: string) => string | undefined,
): boolean {
    if (!getErrorAtPath) return false;
    for (const field of fields) {
        const path = `${prefix}.${field.handle}`;
        if (getErrorAtPath(path)) {
            return true;
        }
        if (field.type === 'group' && field.fields && hasAnyNestedError(field.fields, path, getErrorAtPath)) {
            return true;
        }
    }
    return false;
}
