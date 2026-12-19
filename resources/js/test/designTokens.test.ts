import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join, relative, resolve } from 'node:path';
import { act, renderHook } from '@testing-library/react';
import { beforeEach, describe, expect, it } from 'vitest';
import {
    applyBrandAccent,
    contrastRatio,
    isValidHexColor,
    resolveBrandAccentTokens,
    setTheme,
    useTheme,
} from '@/hooks/useTheme';

const REPO_ROOT = resolve(__dirname, '../../..');
const APP_CSS_PATH = join(REPO_ROOT, 'resources/css/app.css');
const JS_ROOT = join(REPO_ROOT, 'resources/js');

function readCss(): string {
    return readFileSync(APP_CSS_PATH, 'utf8');
}

function extractCssVar(css: string, selector: ':root' | '.dark', varName: string): string {
    const escapedSelector = selector === ':root' ? ':root' : '\\.dark';
    const blockRegex = new RegExp(`${escapedSelector}\\s*\\{([\\s\\S]*?)\\}`, 'g');
    let resolved: string | undefined;
    for (const match of css.matchAll(blockRegex)) {
        const varMatch = match[1].match(new RegExp(`${varName}\\s*:\\s*([^;]+);`));
        if (varMatch) {
            resolved = varMatch[1].trim();
        }
    }
    if (!resolved) {
        throw new Error(`CSS token ${varName} not found under ${selector}`);
    }
    return resolved;
}

function resolveCssHex(css: string, selector: ':root' | '.dark', varName: string): string {
    let value = extractCssVar(css, selector, varName);
    let depth = 0;
    while (value.startsWith('var(') && depth < 5) {
        const inner = value.slice(4, -1).trim();
        value = extractCssVar(css, ':root', inner);
        depth += 1;
    }
    if (!isValidHexColor(value)) {
        throw new Error(`Expected ${varName} in ${selector} to resolve to hex, got "${value}"`);
    }
    return value;
}

function collectSourceFiles(dir: string, out: string[] = []): string[] {
    for (const entry of readdirSync(dir)) {
        const full = join(dir, entry);
        const stat = statSync(full);
        if (stat.isDirectory()) {
            if (entry === 'test') continue;
            collectSourceFiles(full, out);
        } else if (/\.(ts|tsx)$/.test(entry) && !entry.endsWith('.test.ts') && !entry.endsWith('.test.tsx')) {
            out.push(full);
        }
    }
    return out;
}

describe('T4.1 Three-Layer Design Tokens & WCAG AA Contrast', () => {
    const css = readCss();

    it('imports self-hosted Inter and JetBrains Mono variable fonts', () => {
        expect(css).toContain('@import "@fontsource-variable/inter";');
        expect(css).toContain('@import "@fontsource-variable/jetbrains-mono";');
        expect(css).toContain('"Inter Variable"');
        expect(css).toContain('"JetBrains Mono Variable"');
    });

    it('enforces locked Paraframe Design Guide token invariants', () => {
        // Light mode Published emerald must be #047857 (5.48:1 on white)
        expect(resolveCssHex(css, ':root', '--status-published').toUpperCase()).toBe('#047857');
        expect(resolveCssHex(css, '.dark', '--status-published').toUpperCase()).toBe('#34D399');

        // In Review must use Amber — Violet is strictly reserved for AI/MCP
        expect(extractCssVar(css, ':root', '--status-review')).toContain('--p-amber-600');
        expect(extractCssVar(css, '.dark', '--status-review')).toContain('--p-amber-400');
        expect(resolveCssHex(css, ':root', '--status-ai').toUpperCase()).toBe('#6D5CE7');
        expect(resolveCssHex(css, '.dark', '--status-ai').toUpperCase()).toBe('#9A8DF7');
    });

    it('passes WCAG AA (>= 4.5:1) contrast on primary buttons and core text in light and dark modes', () => {
        // Light mode primary CTA button
        const lightAccent = resolveCssHex(css, ':root', '--accent-primary');
        const lightOnAccent = resolveCssHex(css, ':root', '--fg-on-accent');
        expect(contrastRatio(lightAccent, lightOnAccent)).toBeGreaterThanOrEqual(4.5);

        // Dark mode primary CTA button
        const darkAccent = resolveCssHex(css, '.dark', '--accent-primary');
        const darkOnAccent = resolveCssHex(css, '.dark', '--fg-on-accent');
        expect(contrastRatio(darkAccent, darkOnAccent)).toBeGreaterThanOrEqual(4.5);

        // Light mode body text on canvas and surface
        const lightCanvas = resolveCssHex(css, ':root', '--bg-canvas');
        const lightSurface = resolveCssHex(css, ':root', '--bg-surface');
        const lightPrimary = resolveCssHex(css, ':root', '--fg-primary');
        const lightSecondary = resolveCssHex(css, ':root', '--fg-secondary');
        expect(contrastRatio(lightPrimary, lightCanvas)).toBeGreaterThanOrEqual(4.5);
        expect(contrastRatio(lightPrimary, lightSurface)).toBeGreaterThanOrEqual(4.5);
        expect(contrastRatio(lightSecondary, lightSurface)).toBeGreaterThanOrEqual(4.5);

        // Dark mode body text on canvas and surface
        const darkCanvas = resolveCssHex(css, '.dark', '--bg-canvas');
        const darkSurface = resolveCssHex(css, '.dark', '--bg-surface');
        const darkPrimary = resolveCssHex(css, '.dark', '--fg-primary');
        const darkSecondary = resolveCssHex(css, '.dark', '--fg-secondary');
        expect(contrastRatio(darkPrimary, darkCanvas)).toBeGreaterThanOrEqual(4.5);
        expect(contrastRatio(darkPrimary, darkSurface)).toBeGreaterThanOrEqual(4.5);
        expect(contrastRatio(darkSecondary, darkSurface)).toBeGreaterThanOrEqual(4.5);

        // Light published emerald and dark published emerald
        expect(contrastRatio(resolveCssHex(css, ':root', '--status-published'), lightSurface)).toBeGreaterThanOrEqual(4.5);
        expect(contrastRatio(resolveCssHex(css, '.dark', '--status-published'), darkSurface)).toBeGreaterThanOrEqual(4.5);

        // Ink on Coral signal and white on crimson danger-fill in light and dark modes
        const lightSignal = resolveCssHex(css, ':root', '--signal');
        const darkSignal = resolveCssHex(css, '.dark', '--signal');
        const onSignal = resolveCssHex(css, ':root', '--fg-on-signal');
        expect(contrastRatio(lightSignal, onSignal)).toBeGreaterThanOrEqual(4.5);
        expect(contrastRatio(darkSignal, onSignal)).toBeGreaterThanOrEqual(4.5);

        const lightDangerFill = resolveCssHex(css, ':root', '--status-danger-fill');
        const darkDangerFill = resolveCssHex(css, '.dark', '--status-danger-fill');
        const onDanger = resolveCssHex(css, ':root', '--fg-on-danger');
        expect(contrastRatio(lightDangerFill, onDanger)).toBeGreaterThanOrEqual(4.5);
        expect(contrastRatio(darkDangerFill, onDanger)).toBeGreaterThanOrEqual(4.5);
    });

    it('contains zero hardcoded hex colors in CP components, layouts, and pages', () => {
        const files = collectSourceFiles(JS_ROOT).filter((filePath) => {
            const rel = relative(JS_ROOT, filePath).replace(/\\/g, '/');
            // `lib/theme.ts` holds fallback contrast math constants only.
            return rel !== 'lib/theme.ts';
        });

        const hexLiteralPattern = /#[0-9a-fA-F]{3,8}\b/g;
        const violations: string[] = [];

        for (const filePath of files) {
            const source = readFileSync(filePath, 'utf8');
            const matches = source.match(hexLiteralPattern);
            if (matches) {
                violations.push(`${relative(REPO_ROOT, filePath)}: ${matches.join(', ')}`);
            }
        }

        expect(violations).toEqual([]);
    });
});

describe('T4.1 useTheme & Brand Accent Validation', () => {
    beforeEach(() => {
        window.localStorage.clear();
        document.documentElement.classList.remove('dark');
        document.documentElement.removeAttribute('style');
        setTheme('system');
    });

    it('persists light, dark, and system preferences and updates html.dark class', () => {
        const { result } = renderHook(() => useTheme());
        expect(result.current.theme).toBe('system');

        act(() => {
            result.current.setTheme('dark');
        });
        expect(result.current.theme).toBe('dark');
        expect(result.current.resolvedTheme).toBe('dark');
        expect(document.documentElement.classList.contains('dark')).toBe(true);
        expect(window.localStorage.getItem('stoke-theme')).toBe('dark');

        act(() => {
            result.current.setTheme('light');
        });
        expect(result.current.theme).toBe('light');
        expect(result.current.resolvedTheme).toBe('light');
        expect(document.documentElement.classList.contains('dark')).toBe(false);
        expect(window.localStorage.getItem('stoke-theme')).toBe('light');
    });

    it('strictly validates brand accent hex and rejects CSS injection strings', () => {
        expect(isValidHexColor('#0F766E')).toBe(true);
        expect(isValidHexColor('#abc')).toBe(true);
        expect(isValidHexColor('#1B1B1F; } </style><script>alert(1)</script>')).toBe(false);
        expect(isValidHexColor('rgb(1,2,3)')).toBe(false);
        expect(resolveBrandAccentTokens('#1B1B1F')).toBeNull();
        expect(resolveBrandAccentTokens('#1b1b1f')).toBeNull();

        applyBrandAccent('#0F766E');
        expect(document.documentElement.style.getPropertyValue('--accent-primary')).toBe('#0F766E');
        expect(document.documentElement.style.getPropertyValue('--fg-on-accent')).toBe('#FFFFFF');
        expect(document.documentElement.style.getPropertyValue('--signal')).toBe('#0F766E');
        expect(document.documentElement.style.getPropertyValue('--signal-strong')).toBe('#0F766E');
        expect(document.documentElement.style.getPropertyValue('--fg-on-signal')).toBe('#FFFFFF');
        expect(document.documentElement.style.getPropertyValue('--border-accent-soft')).toBe(
            'rgb(15 118 110 / 0.35)',
        );
        expect(document.documentElement.style.getPropertyValue('--bg-row-selected')).toBe(
            'rgb(15 118 110 / 0.08)',
        );

        // Bright custom accents use dark foreground on both buttons and signal fills
        applyBrandAccent('#FBBF24');
        expect(document.documentElement.style.getPropertyValue('--fg-on-accent')).toBe(
            'var(--p-obsidian-950)',
        );
        expect(document.documentElement.style.getPropertyValue('--fg-on-signal')).toBe(
            'var(--p-obsidian-950)',
        );

        // Malicious or default values clear all custom overrides cleanly
        applyBrandAccent('#0F766E; background: red');
        expect(document.documentElement.style.getPropertyValue('--accent-primary')).toBe('');
        expect(document.documentElement.style.getPropertyValue('--signal')).toBe('');
        expect(document.documentElement.style.getPropertyValue('--signal-strong')).toBe('');
        expect(document.documentElement.style.getPropertyValue('--fg-on-signal')).toBe('');
        expect(document.documentElement.style.getPropertyValue('--border-accent-soft')).toBe('');
        expect(document.documentElement.style.getPropertyValue('--bg-row-selected')).toBe('');

        applyBrandAccent('#0F766E');
        applyBrandAccent('#1B1B1F');
        expect(document.documentElement.style.getPropertyValue('--accent-primary')).toBe('');
        expect(document.documentElement.style.getPropertyValue('--signal')).toBe('');
    });
});
