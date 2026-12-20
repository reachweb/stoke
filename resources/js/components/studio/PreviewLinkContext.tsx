import * as React from 'react';

export interface PreviewBlockHostController {
    expandBlock: (blockId: string) => void;
    moveBlock?: (blockId: string, direction: 'up' | 'down') => boolean;
    hideBlock?: (blockId: string) => boolean;
}

export interface PreviewLinkContextValue {
    /** Canonical RHF `data-field-path` of the currently preview-linked field (e.g. `data.author`). */
    linkedFieldPath: string | null;
    /** Block ID of the currently preview-linked Replicator or Aesop block card. */
    linkedBlockId: string | null;
    /** Registers a mounted Replicator or Aesop editor so preview clicks can expand/move/hide blocks. */
    registerBlockHost: (ownerKey: string, controller: PreviewBlockHostController) => void;
    /** Unregisters a previously registered block host on unmount. */
    unregisterBlockHost: (ownerKey: string) => void;
}

const DEFAULT_CONTEXT: PreviewLinkContextValue = {
    linkedFieldPath: null,
    linkedBlockId: null,
    registerBlockHost: () => {},
    unregisterBlockHost: () => {},
};

const PreviewLinkContext = React.createContext<PreviewLinkContextValue>(DEFAULT_CONTEXT);

export const PreviewLinkProvider = PreviewLinkContext.Provider;

export function usePreviewLinkContext(): PreviewLinkContextValue {
    return React.useContext(PreviewLinkContext);
}
