import { StrictMode, type CSSProperties } from 'react';
import { createRoot } from 'react-dom/client';
import { createInertiaApp, router, socketId, type ResolvedComponent } from '@inertiajs/react';
import { AlertCircle, AlertTriangle, CheckCircle2, Info } from 'lucide-react';
import { Toaster } from 'sonner';
import { TooltipProvider } from '@/components/ui/tooltip';
import { dispatchFlashToast, setFlashHistoryRestore } from '@/hooks/useFlashToasts';
import {
    applyBrandAccent,
    applyThemeToDocument,
    getTheme,
    subscribeTheme,
    useTheme,
} from '@/hooks/useTheme';
import { handleInertiaCsrfHttpException } from '@/lib/csrf';
import {
    configureRealtime,
    createStokeLiveOptions,
    disconnectRealtime,
    getRealtimeSocketId,
    readInitialReverbConfigFromDom,
} from '@/lib/echo';
import type { SharedBrand, SharedReverbConfig } from '@/types/inertia';

const TOASTER_STYLE = {
    '--normal-bg': 'var(--bg-elevated)',
    '--normal-text': 'var(--fg-primary)',
    '--normal-border': 'var(--border-subtle)',
    '--border-radius': 'var(--p-radius-md)',
    zIndex: 140,
} as CSSProperties;

function StudioToaster() {
    const { resolvedTheme } = useTheme();

    return (
        <Toaster
            theme={resolvedTheme}
            position="bottom-right"
            style={TOASTER_STYLE}
            icons={{
                success: (
                    <CheckCircle2
                        className="h-4 w-4 text-published"
                        strokeWidth={1.75}
                        aria-hidden="true"
                    />
                ),
                error: (
                    <AlertCircle
                        className="h-4 w-4 text-danger"
                        strokeWidth={1.75}
                        aria-hidden="true"
                    />
                ),
                warning: (
                    <AlertTriangle
                        className="h-4 w-4 text-review"
                        strokeWidth={1.75}
                        aria-hidden="true"
                    />
                ),
                info: (
                    <Info
                        className="h-4 w-4 text-info"
                        strokeWidth={1.75}
                        aria-hidden="true"
                    />
                ),
            }}
            toastOptions={{
                classNames: {
                    toast: 'bg-elevated text-ink border border-border shadow-md rounded-md font-sans',
                    description: '!text-ink-secondary',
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
    configureRealtime(readInitialReverbConfigFromDom());
    socketId.resolveUsing(() => getRealtimeSocketId());

    const syncPageRuntime = (pageProps: Record<string, unknown>) => {
        const brand = pageProps.brand as SharedBrand | undefined;
        applyBrandAccent(brand?.accentHex);
        const reverb = pageProps.reverb as SharedReverbConfig | undefined;
        configureRealtime(reverb);
    };

    const stopThemeSync = subscribeTheme(() => {});
    // Sync before page swap so `live` props on login/logout or `replace: true` visits see
    // the updated Reverb client before Inertia subscribes.
    const stopBeforeUpdateSync = router.on('beforeUpdate', (event) => {
        setFlashHistoryRestore(false);
        syncPageRuntime(event.detail.page.props as Record<string, unknown>);
    });
    const stopNavigateSync = router.on('navigate', (event) => {
        if (event.detail.type !== 'history') {
            setFlashHistoryRestore(false);
        }
        syncPageRuntime(event.detail.page.props as Record<string, unknown>);
    });
    // Handle Inertia v3 native top-level `page.flash` events cleanly across all pages
    // (deduplicated with `useFlashToasts` via a shared WeakSet so flashes never double-toast).
    const stopFlashSync = router.on('flash', (event) => {
        setFlashHistoryRestore(false);
        dispatchFlashToast(event.detail.flash);
    });
    // Intercept Laravel `PreventRequestForgery` 403 (`X-CSRF-Error: token-mismatch`) responses
    // without wiping unsaved form state or showing Inertia's raw iframe error modal.
    const stopHttpExceptionSync = router.on('httpException', (event) => {
        handleInertiaCsrfHttpException(event);
    });

    import.meta.hot?.dispose(() => {
        stopThemeSync();
        stopBeforeUpdateSync();
        stopNavigateSync();
        stopFlashSync();
        stopHttpExceptionSync();
        disconnectRealtime();
    });

    const nonce = getCspNonce();

    createInertiaApp({
        nonce,
        live: createStokeLiveOptions(),
        title: (title, page) => {
            const pageBrand = page?.props?.brand as SharedBrand | undefined;
            const appName = resolveBrandName(pageBrand);
            return title ? `${title} — ${appName}` : appName;
        },
        resolve: resolvePage,
        setup({ el, App, props }) {
            const initialBrand = props.initialPage.props.brand as SharedBrand | undefined;
            applyBrandAccent(initialBrand?.accentHex);
            const initialReverb = props.initialPage.props.reverb as SharedReverbConfig | undefined;
            configureRealtime(initialReverb);

            createRoot(el).render(
                <StrictMode>
                    <TooltipProvider delayDuration={300}>
                        <App {...props} />
                        <StudioToaster />
                    </TooltipProvider>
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
