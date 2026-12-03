import { StrictMode, type CSSProperties } from 'react';
import { createRoot } from 'react-dom/client';
import { createInertiaApp, router, type ResolvedComponent } from '@inertiajs/react';
import { Toaster } from 'sonner';
import {
    applyBrandAccent,
    applyThemeToDocument,
    getTheme,
    subscribeTheme,
    useTheme,
} from '@/lib/theme';
import type { SharedBrand } from '@/types/inertia';

const TOASTER_STYLE = {
    '--normal-bg': 'var(--bg-elevated)',
    '--normal-text': 'var(--fg-primary)',
    '--normal-border': 'var(--border-subtle)',
    '--border-radius': 'var(--p-radius-md)',
} as CSSProperties;

function StudioToaster() {
    const { resolvedTheme } = useTheme();

    return (
        <Toaster
            theme={resolvedTheme}
            position="bottom-right"
            style={TOASTER_STYLE}
            toastOptions={{
                classNames: {
                    toast: 'bg-elevated text-ink border border-border shadow-md rounded-md font-sans',
                    description: 'text-ink-secondary',
                    actionButton: 'bg-accent text-on-accent',
                    cancelButton: 'bg-subtle text-ink-secondary',
                },
            }}
        />
    );
}

function getCspNonce(): string | undefined {
    const content = document
        .querySelector<HTMLMetaElement>('meta[name="csp-nonce"]')
        ?.getAttribute('content')
        ?.trim();
    return content ? content : undefined;
}

function resolveBrandName(brand?: SharedBrand): string {
    const trimmed = brand?.name?.trim();
    return trimmed && trimmed.length > 0 ? trimmed : 'Stoke';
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
    const stopThemeSync = subscribeTheme(() => {});
    const stopBrandSync = router.on('navigate', (event) => {
        const brand = event.detail.page.props.brand as SharedBrand | undefined;
        applyBrandAccent(brand?.accentHex);
    });

    import.meta.hot?.dispose(() => {
        stopThemeSync();
        stopBrandSync();
    });

    const nonce = getCspNonce();

    createInertiaApp({
        nonce,
        title: (title, page) => {
            const pageBrand = page?.props?.brand as SharedBrand | undefined;
            const appName = resolveBrandName(pageBrand);
            return title ? `${title} — ${appName}` : appName;
        },
        resolve: resolvePage,
        setup({ el, App, props }) {
            const initialBrand = props.initialPage.props.brand as SharedBrand | undefined;
            applyBrandAccent(initialBrand?.accentHex);

            createRoot(el).render(
                <StrictMode>
                    <App {...props} />
                    <StudioToaster />
                </StrictMode>,
            );
        },
        progress: {
            color: 'var(--accent-primary)',
            showSpinner: false,
        },
    }).catch((error: unknown) => {
        console.error('[Stoke CP] Failed to initialize Inertia app:', error);
    });
}
