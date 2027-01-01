import '@inertiajs/core';

export interface SharedBrand {
    name: string;
    logoSvg?: string | null;
    accentHex: string;
    cpPrefix: string;
    version?: string;
}

export interface SharedUser {
    id: number;
    name: string;
    email: string;
    initials: string;
    isSuperAdmin: boolean;
    roles: string[];
    primaryRole: string;
    permissions: string[];
}

export interface SharedAuth {
    user: SharedUser | null;
}

export interface SharedNavCollection {
    handle: string;
    title: string;
    entryCount: number;
    routePattern?: string | null;
}

export interface SharedNavTaxonomy {
    handle: string;
    title: string;
    termCount: number;
}

export interface SharedNavGlobal {
    handle: string;
    title: string;
}

export interface SharedGitSummary {
    enabled: boolean;
    isRepo?: boolean;
    branch: string;
    ahead: number;
    behind?: number;
    syncing?: boolean;
    hasConflict?: boolean;
    syncStatus?: string | null;
    prUrl?: string | null;
    syncedLabel: string;
}

export interface SharedNav {
    collections: SharedNavCollection[];
    taxonomies: SharedNavTaxonomy[];
    globals: SharedNavGlobal[];
    formsCount?: number;
    formsUnreadCount?: number;
    navigationsCount: number;
    assetsCount: number;
    git: SharedGitSummary;
}

export interface SharedSite {
    handle: string;
    name: string;
    locale: string;
    urlPrefix: string;
    domain: string;
    /** Public homepage: a path on this host, or an absolute URL when another host serves the site. */
    homeUrl?: string;
    monogram: string;
    isDefault: boolean;
}

export interface SharedFlashToast {
    title: string;
    description?: string;
    variant?: 'default' | 'success' | 'error' | 'warning';
}

export interface SharedFlash {
    success?: string | null;
    error?: string | null;
    info?: string | null;
    warning?: string | null;
    toast?: SharedFlashToast | null;
    [key: string]: unknown;
}

export interface SharedReverbConfig {
    enabled: boolean;
    key: string | null;
    wsHost: string | null;
    wsPort: number | null;
    wssPort: number | null;
    wsPath: string;
    forceTls: boolean;
    authEndpoint: string;
}

export interface SharedAiCapabilities {
    text: boolean;
    embeddings: boolean;
    classification: boolean;
    images: boolean;
    audio: boolean;
    transcription: boolean;
    altText: boolean;
}

export interface SharedAiConfig {
    enabled: boolean;
    draftOnlyPolicy: boolean;
    modelTier: 'cheapest' | 'balanced' | 'smartest' | string;
    capabilities: SharedAiCapabilities;
    semanticSearchEnabled: boolean;
    dailyTokenUsage: number;
    dailyTokenBudget: number | null;
}

export interface SharedMediaPreset {
    name: string;
    width: number | null;
    height: number | null;
    fit: 'cover' | 'contain' | 'crop' | 'inside' | string;
}

export interface SharedMediaLimits {
    maxWidth: number;
    maxHeight: number;
}

export interface SharedPageProps {
    brand: SharedBrand;
    auth: SharedAuth;
    nav: SharedNav;
    sites: SharedSite[];
    activeSite: SharedSite;
    flash: SharedFlash;
    aiPendingCount: number;
    reverb?: SharedReverbConfig;
    ai?: SharedAiConfig;
    mediaPresets?: SharedMediaPreset[];
    mediaLimits?: SharedMediaLimits;
    errors: Record<string, string>;
    [key: string]: unknown;
}

declare module '@inertiajs/core' {
    export interface InertiaConfig {
        sharedPageProps: SharedPageProps;
        flashDataType: SharedFlash;
    }
}

declare module 'react' {
    // eslint-disable-next-line @typescript-eslint/no-unused-vars
    interface HTMLAttributes<T> {
        /** Inertia.js scroll-preservation region attribute (`[scroll-region]`). */
        'scroll-region'?: string;
    }
}
