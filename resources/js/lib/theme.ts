import { useSyncExternalStore } from 'react';

export type ThemePreference = 'light' | 'dark' | 'system';
export type ResolvedTheme = 'light' | 'dark';

export interface UseThemeResult {
    theme: ThemePreference;
    resolvedTheme: ResolvedTheme;
    setTheme: (preference: ThemePreference) => ThemePreference;
}

export interface ResolvedBrandAccent {
    primary: string;
    hover: string;
    soft: string;
    borderSoft: string;
    rowSelected: string;
    signal: string;
    signalStrong: string;
    onAccent: string;
    onSignal: string;
}

const THEME_STORAGE_KEY = 'stoke-theme';
const DARK_MEDIA_QUERY = '(prefers-color-scheme: dark)';
const HEX_COLOR_PATTERN = /^#(?:[0-9a-fA-F]{3}|[0-9a-fA-F]{6})$/;
const DEFAULT_ACCENT_RGB: readonly [number, number, number] = [27, 27, 31];
const WHITE_LUMINANCE = 1.0;
const OBSIDIAN_950_LUMINANCE = 0.0041;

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

/**
 * Strict hex color validator matching `#RGB` or `#RRGGBB` (blocks CSS injection).
 */
export function isValidHexColor(candidate?: string | null): candidate is string {
    return typeof candidate === 'string' && HEX_COLOR_PATTERN.test(candidate.trim());
}

/**
 * Parse a validated `#RGB` or `#RRGGBB` hex string into `[r, g, b]` bytes.
 */
export function parseHexRgb(hex: string): readonly [number, number, number] {
    const trimmed = hex.trim();
    if (trimmed.length === 4) {
        const r = Number.parseInt(trimmed[1] + trimmed[1], 16);
        const g = Number.parseInt(trimmed[2] + trimmed[2], 16);
        const b = Number.parseInt(trimmed[3] + trimmed[3], 16);
        return [r, g, b];
    }

    const r = Number.parseInt(trimmed.slice(1, 3), 16);
    const g = Number.parseInt(trimmed.slice(3, 5), 16);
    const b = Number.parseInt(trimmed.slice(5, 7), 16);
    return [r, g, b];
}

function formatHexRgb(r: number, g: number, b: number): string {
    const toByte = (v: number) => Math.max(0, Math.min(255, Math.round(v))).toString(16).padStart(2, '0');
    return `#${toByte(r)}${toByte(g)}${toByte(b)}`.toUpperCase();
}

function srgbChannelToLinear(channel: number): number {
    const normalized = channel / 255;
    return normalized <= 0.03928
        ? normalized / 12.92
        : ((normalized + 0.055) / 1.055) ** 2.4;
}

/**
 * WCAG 2.1 relative luminance for an sRGB triple.
 */
export function relativeLuminance(r: number, g: number, b: number): number {
    return (
        0.2126 * srgbChannelToLinear(r) +
        0.7152 * srgbChannelToLinear(g) +
        0.0722 * srgbChannelToLinear(b)
    );
}

/**
 * WCAG 2.1 contrast ratio between two hex colors (`#RGB` or `#RRGGBB`).
 */
export function contrastRatio(hexA: string, hexB: string): number {
    const [r1, g1, b1] = parseHexRgb(hexA);
    const [r2, g2, b2] = parseHexRgb(hexB);
    const l1 = relativeLuminance(r1, g1, b1);
    const l2 = relativeLuminance(r2, g2, b2);
    const lighter = Math.max(l1, l2);
    const darker = Math.min(l1, l2);
    return (lighter + 0.05) / (darker + 0.05);
}

/**
 * Evaluates WCAG 2.1 contrast of an accent hex color against white (`#FFFFFF`) for live
 * Settings preview badges without scattering raw hex literals across React components.
 */
export function evaluateAccentContrast(hex: string): {
    valid: boolean;
    ratio: number;
    ratioLabel: string;
    passesAa: boolean;
    passesAaLarge: boolean;
} {
    if (!isValidHexColor(hex)) {
        return {
            valid: false,
            ratio: 0,
            ratioLabel: 'Invalid',
            passesAa: false,
            passesAaLarge: false,
        };
    }
    const ratio = contrastRatio(hex, '#FFFFFF');
    return {
        valid: true,
        ratio,
        ratioLabel: `${ratio.toFixed(1)}:1`,
        passesAa: ratio >= 4.5,
        passesAaLarge: ratio >= 3.0,
    };
}

/**
 * Compute derived semantic accent tokens for a custom white-label brand hex color.
 * Returns `null` for invalid strings or the default Stoke Ink (`#1B1B1F`) so built-in
 * light/dark Ink and Coral tokens remain untouched.
 */
export function resolveBrandAccentTokens(accentHex?: string | null): ResolvedBrandAccent | null {
    if (!isValidHexColor(accentHex)) {
        return null;
    }

    const [r, g, b] = parseHexRgb(accentHex);
    if (
        r === DEFAULT_ACCENT_RGB[0] &&
        g === DEFAULT_ACCENT_RGB[1] &&
        b === DEFAULT_ACCENT_RGB[2]
    ) {
        return null;
    }

    const primary = formatHexRgb(r, g, b);
    const hover = formatHexRgb(r * 0.85, g * 0.85, b * 0.85);
    const soft = `rgb(${r} ${g} ${b} / 0.12)`;
    const borderSoft = `rgb(${r} ${g} ${b} / 0.35)`;
    const rowSelected = `rgb(${r} ${g} ${b} / 0.08)`;

    const accentLuminance = relativeLuminance(r, g, b);
    const whiteContrast = (WHITE_LUMINANCE + 0.05) / (accentLuminance + 0.05);
    const darkContrast = (accentLuminance + 0.05) / (OBSIDIAN_950_LUMINANCE + 0.05);
    const onAccent = whiteContrast >= darkContrast ? '#FFFFFF' : 'var(--p-obsidian-950)';

    return {
        primary,
        hover,
        soft,
        borderSoft,
        rowSelected,
        signal: primary,
        signalStrong: primary,
        onAccent,
        onSignal: onAccent,
    };
}

function clearCustomBrandAccent(style: CSSStyleDeclaration): void {
    style.removeProperty('--accent-primary');
    style.removeProperty('--accent-primary-hover');
    style.removeProperty('--accent-soft');
    style.removeProperty('--border-accent-soft');
    style.removeProperty('--bg-row-selected');
    style.removeProperty('--border-focus');
    style.removeProperty('--fg-on-accent');
    style.removeProperty('--signal');
    style.removeProperty('--signal-strong');
    style.removeProperty('--fg-on-signal');
}

/**
 * Strictly validate a custom brand accent hex string and apply semantic accent and signal CSS
 * custom properties with WCAG-compliant foreground tokens when customized from the default.
 */
export function applyBrandAccent(accentHex?: string): void {
    if (typeof document === 'undefined') {
        return;
    }

    const rootStyle = document.documentElement.style;
    const resolved = resolveBrandAccentTokens(accentHex);

    if (!resolved) {
        clearCustomBrandAccent(rootStyle);
        document.getElementById('stoke-brand-accent')?.remove();
        return;
    }

    rootStyle.setProperty('--accent-primary', resolved.primary);
    rootStyle.setProperty('--accent-primary-hover', resolved.hover);
    rootStyle.setProperty('--accent-soft', resolved.soft);
    rootStyle.setProperty('--border-accent-soft', resolved.borderSoft);
    rootStyle.setProperty('--bg-row-selected', resolved.rowSelected);
    rootStyle.setProperty('--border-focus', resolved.primary);
    rootStyle.setProperty('--fg-on-accent', resolved.onAccent);
    rootStyle.setProperty('--signal', resolved.signal);
    rootStyle.setProperty('--signal-strong', resolved.signalStrong);
    rootStyle.setProperty('--fg-on-signal', resolved.onSignal);
}
