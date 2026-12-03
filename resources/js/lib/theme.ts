import { useSyncExternalStore } from 'react';

export type ThemePreference = 'light' | 'dark' | 'system';
export type ResolvedTheme = 'light' | 'dark';

export interface UseThemeResult {
    theme: ThemePreference;
    resolvedTheme: ResolvedTheme;
    setTheme: (preference: ThemePreference) => ThemePreference;
}

const THEME_STORAGE_KEY = 'stoke-theme';
const DARK_MEDIA_QUERY = '(prefers-color-scheme: dark)';
const HEX_COLOR_PATTERN = /^#(?:[0-9a-fA-F]{3}|[0-9a-fA-F]{6})$/;
const DEFAULT_ACCENT_RGB: readonly [number, number, number] = [200, 78, 29];
const STONE_50_LUMINANCE = 0.9617;
const OBSIDIAN_950_LUMINANCE = 0.0033;

type ThemeListener = () => void;

const listeners = new Set<ThemeListener>();
let memoryTheme: ThemePreference | null = null;
let teardownPlatformListeners: (() => void) | null = null;

function isThemePreference(value: string | null): value is ThemePreference {
    return value === 'light' || value === 'dark' || value === 'system';
}

function getSystemPrefersDark(): boolean {
    if (typeof window === 'undefined' || !window.matchMedia) {
        return false;
    }
    return window.matchMedia(DARK_MEDIA_QUERY).matches;
}

function resolveTheme(preference: ThemePreference): ResolvedTheme {
    if (preference === 'dark') {
        return 'dark';
    }
    if (preference === 'light') {
        return 'light';
    }
    return getSystemPrefersDark() ? 'dark' : 'light';
}

function notifyListeners(): void {
    for (const listener of listeners) {
        listener();
    }
}

function attachPlatformListeners(): void {
    if (teardownPlatformListeners || typeof window === 'undefined') {
        return;
    }

    const handleStorage = (event: StorageEvent): void => {
        if (event.key !== null && event.key !== THEME_STORAGE_KEY) {
            return;
        }
        memoryTheme = isThemePreference(event.newValue) ? event.newValue : null;
        applyThemeToDocument(getTheme());
        notifyListeners();
    };

    window.addEventListener('storage', handleStorage);

    const media = window.matchMedia ? window.matchMedia(DARK_MEDIA_QUERY) : null;
    const handleMediaChange = (): void => {
        if (getTheme() === 'system') {
            applyThemeToDocument('system');
            notifyListeners();
        }
    };

    if (media) {
        media.addEventListener('change', handleMediaChange);
    }

    teardownPlatformListeners = () => {
        window.removeEventListener('storage', handleStorage);
        if (media) {
            media.removeEventListener('change', handleMediaChange);
        }
        teardownPlatformListeners = null;
    };
}

/**
 * Read the persisted Control Panel theme preference (`light` | `dark` | `system`).
 */
export function getTheme(): ThemePreference {
    if (typeof window === 'undefined') {
        return 'system';
    }
    try {
        const stored = window.localStorage.getItem(THEME_STORAGE_KEY);
        if (isThemePreference(stored)) {
            return stored;
        }
    } catch {
        // Fall back to in-memory session preference when storage is unavailable.
    }
    return memoryTheme ?? 'system';
}

/**
 * Resolve the active Control Panel appearance (`light` | `dark`) for a preference.
 */
export function getResolvedTheme(preference: ThemePreference = getTheme()): ResolvedTheme {
    return resolveTheme(preference);
}

/**
 * Apply the resolved theme class and `color-scheme` property to `document.documentElement`.
 */
export function applyThemeToDocument(preference: ThemePreference = getTheme()): ResolvedTheme {
    const resolved = resolveTheme(preference);
    if (typeof document !== 'undefined') {
        const isDark = resolved === 'dark';
        document.documentElement.classList.toggle('dark', isDark);
        document.documentElement.style.colorScheme = resolved;
    }
    return resolved;
}

/**
 * Persist and immediately apply the Control Panel theme preference (`light` | `dark` | `system`).
 */
export function setTheme(preference: ThemePreference): ThemePreference {
    memoryTheme = preference;
    if (typeof window !== 'undefined') {
        try {
            window.localStorage.setItem(THEME_STORAGE_KEY, preference);
        } catch {
            // Ignore storage quota or private-mode errors and still apply to the DOM.
        }
    }
    applyThemeToDocument(preference);
    notifyListeners();
    return preference;
}

/**
 * Subscribe to theme changes across local updates, cross-tab `storage` events,
 * and OS `prefers-color-scheme` changes. Returns a cleanup function.
 */
export function subscribeTheme(listener: ThemeListener): () => void {
    listeners.add(listener);
    attachPlatformListeners();

    return () => {
        listeners.delete(listener);
        if (listeners.size === 0 && teardownPlatformListeners) {
            teardownPlatformListeners();
        }
    };
}

function getServerThemeSnapshot(): ThemePreference {
    return 'system';
}

function getServerResolvedThemeSnapshot(): ResolvedTheme {
    return 'light';
}

/**
 * React hook backed by `useSyncExternalStore` for flicker-free theme state and live OS/tab sync.
 */
export function useTheme(): UseThemeResult {
    const theme = useSyncExternalStore(subscribeTheme, getTheme, getServerThemeSnapshot);
    const resolvedTheme = useSyncExternalStore(
        subscribeTheme,
        getResolvedTheme,
        getServerResolvedThemeSnapshot,
    );

    return {
        theme,
        resolvedTheme,
        setTheme,
    };
}

function parseHexRgb(hex: string): readonly [number, number, number] {
    if (hex.length === 4) {
        const r = Number.parseInt(hex[1] + hex[1], 16);
        const g = Number.parseInt(hex[2] + hex[2], 16);
        const b = Number.parseInt(hex[3] + hex[3], 16);
        return [r, g, b];
    }

    const r = Number.parseInt(hex.slice(1, 3), 16);
    const g = Number.parseInt(hex.slice(3, 5), 16);
    const b = Number.parseInt(hex.slice(5, 7), 16);
    return [r, g, b];
}

function srgbChannelToLinear(channel: number): number {
    const normalized = channel / 255;
    return normalized <= 0.03928
        ? normalized / 12.92
        : ((normalized + 0.055) / 1.055) ** 2.4;
}

function relativeLuminance(r: number, g: number, b: number): number {
    return (
        0.2126 * srgbChannelToLinear(r) +
        0.7152 * srgbChannelToLinear(g) +
        0.0722 * srgbChannelToLinear(b)
    );
}

function clearCustomBrandAccent(style: CSSStyleDeclaration): void {
    style.removeProperty('--accent-primary');
    style.removeProperty('--border-focus');
    style.removeProperty('--fg-on-accent');
}

/**
 * Strictly validate a custom brand accent hex string and apply semantic accent CSS custom
 * properties with a WCAG-compliant on-accent foreground token when customized from the default.
 */
export function applyBrandAccent(accentHex?: string): void {
    if (typeof document === 'undefined') {
        return;
    }

    const rootStyle = document.documentElement.style;
    const candidate = accentHex?.trim();

    if (!candidate || !HEX_COLOR_PATTERN.test(candidate)) {
        clearCustomBrandAccent(rootStyle);
        return;
    }

    const [r, g, b] = parseHexRgb(candidate);
    if (
        r === DEFAULT_ACCENT_RGB[0] &&
        g === DEFAULT_ACCENT_RGB[1] &&
        b === DEFAULT_ACCENT_RGB[2]
    ) {
        clearCustomBrandAccent(rootStyle);
        return;
    }

    const accentLuminance = relativeLuminance(r, g, b);
    const lightContrast = (STONE_50_LUMINANCE + 0.05) / (accentLuminance + 0.05);
    const darkContrast = (accentLuminance + 0.05) / (OBSIDIAN_950_LUMINANCE + 0.05);
    const onAccentToken =
        lightContrast >= darkContrast ? 'var(--p-stone-50)' : 'var(--p-obsidian-950)';

    rootStyle.setProperty('--accent-primary', candidate);
    rootStyle.setProperty('--border-focus', candidate);
    rootStyle.setProperty('--fg-on-accent', onAccentToken);
}
