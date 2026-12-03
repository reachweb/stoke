import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { createInertiaApp, type ResolvedComponent } from '@inertiajs/react';
import { Toaster } from 'sonner';

export type ThemePreference = 'light' | 'dark' | 'system';

const THEME_STORAGE_KEY = 'stoke-theme';

function isThemePreference(value: string | null): value is ThemePreference {
    return value === 'light' || value === 'dark' || value === 'system';
}

function resolveIsDark(preference: ThemePreference): boolean {
    if (preference === 'dark') {
        return true;
    }
    if (preference === 'light') {
        return false;
    }
    if (typeof window === 'undefined' || !window.matchMedia) {
        return false;
    }
    return window.matchMedia('(prefers-color-scheme: dark)').matches;
}

function applyThemeToDocument(preference: ThemePreference): void {
    if (typeof document === 'undefined') {
        return;
    }
    const isDark = resolveIsDark(preference);
    document.documentElement.classList.toggle('dark', isDark);
    document.documentElement.style.colorScheme = isDark ? 'dark' : 'light';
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
        return isThemePreference(stored) ? stored : 'system';
    } catch {
        return 'system';
    }
}

/**
 * Persist and immediately apply the Control Panel theme preference (`light` | `dark` | `system`).
 */
export function setTheme(preference: ThemePreference): ThemePreference {
    if (typeof window !== 'undefined') {
        try {
            window.localStorage.setItem(THEME_STORAGE_KEY, preference);
        } catch {
            // Ignore storage quota or private-mode errors and still apply to the DOM.
        }
    }
    applyThemeToDocument(preference);
    return preference;
}

function initSystemThemeListener(): void {
    if (typeof window === 'undefined' || !window.matchMedia) {
        return;
    }
    const media = window.matchMedia('(prefers-color-scheme: dark)');
    const handleChange = (): void => {
        if (getTheme() === 'system') {
            applyThemeToDocument('system');
        }
    };
    media.addEventListener('change', handleChange);
}

const pageModules = import.meta.glob<{ default: ResolvedComponent }>('./pages/**/*.tsx');

async function resolvePage(name: string): Promise<ResolvedComponent> {
    const path = `./pages/${name}.tsx`;
    const loader = pageModules[path];

    if (!loader) {
        throw new Error(`Inertia page component "${name}" could not be found at "${path}".`);
    }

    const module = await loader();
    return module.default;
}

if (typeof document !== 'undefined') {
    applyThemeToDocument(getTheme());
    initSystemThemeListener();

    void createInertiaApp({
        title: (title) => (title ? `${title} — Stoke` : 'Stoke'),
        resolve: resolvePage,
        setup({ el, App, props }) {
            createRoot(el).render(
                <StrictMode>
                    <App {...props} />
                    <Toaster
                        position="bottom-right"
                        toastOptions={{
                            classNames: {
                                toast: 'bg-elevated text-ink border border-border shadow-md rounded-md font-sans',
                                description: 'text-ink-secondary',
                                actionButton: 'bg-accent text-on-accent',
                                cancelButton: 'bg-subtle text-ink-secondary',
                            },
                        }}
                    />
                </StrictMode>,
            );
        },
        progress: {
            color: 'var(--accent-primary)',
            showSpinner: false,
        },
    });
}
