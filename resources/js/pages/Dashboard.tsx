import { Head } from '@inertiajs/react';
import {
    CheckCircle2,
    Clock,
    FileText,
    Layers,
    Monitor,
    Moon,
    Sparkles,
    Sun,
} from 'lucide-react';
import { toast } from 'sonner';
import { useTheme, type ThemePreference } from '@/lib/theme';
import type { SharedBrand } from '@/types/inertia';

export type { SharedBrand };

export interface DashboardProps {
    brand?: SharedBrand;
    version?: string;
    environment?: string;
}

interface ThemeOption {
    value: ThemePreference;
    label: string;
    icon: typeof Sun;
}

const THEME_OPTIONS: readonly ThemeOption[] = [
    { value: 'light', label: 'Light', icon: Sun },
    { value: 'dark', label: 'Dark', icon: Moon },
    { value: 'system', label: 'System', icon: Monitor },
];

export default function Dashboard({
    brand = { name: 'Stoke', accentHex: '', cpPrefix: '/cp' },
    version = '0.1.0',
    environment = 'local',
}: DashboardProps) {
    const { theme, setTheme } = useTheme();
    const brandInitial = brand.name.trim().charAt(0).toUpperCase() || 'S';

    function handleThemeChange(next: ThemePreference): void {
        setTheme(next);
        toast(`Appearance set to ${next}`, {
            description: 'Stored in local workspace preferences.',
        });
    }

    return (
        <>
            <Head title="Dashboard" />
            <div className="min-h-screen bg-canvas text-ink transition-colors">
                <header className="sticky top-0 z-10 h-[var(--topbar-height)] border-b border-border bg-surface/95 backdrop-blur-sm">
                    <div className="mx-auto flex h-full max-w-5xl items-center justify-between px-6">
                        <div className="flex items-center gap-3">
                            <span
                                className="flex h-7 w-7 items-center justify-center rounded-sm bg-accent text-xs font-semibold tracking-tight text-on-accent shadow-sm"
                                aria-hidden="true"
                            >
                                {brandInitial}
                            </span>
                            <div className="flex items-baseline gap-2.5">
                                <span className="text-sm font-semibold tracking-tight text-ink">
                                    {brand.name}
                                </span>
                                <span className="rounded-sm border border-border bg-subtle px-1.5 py-0.5 font-mono text-[11px] text-ink-secondary">
                                    v{version}
                                </span>
                            </div>
                        </div>

                        <div
                            className="inline-flex items-center rounded-md border border-border bg-subtle p-0.5"
                            role="group"
                            aria-label="Theme preference"
                        >
                            {THEME_OPTIONS.map(({ value, label, icon: Icon }) => {
                                const active = theme === value;
                                return (
                                    <button
                                        key={value}
                                        type="button"
                                        onClick={() => handleThemeChange(value)}
                                        aria-pressed={active}
                                        className={
                                            active
                                                ? 'inline-flex items-center gap-1.5 rounded-sm bg-surface px-2.5 py-1 text-xs font-medium text-ink shadow-sm focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-border-focus'
                                                : 'inline-flex items-center gap-1.5 rounded-sm px-2.5 py-1 text-xs font-medium text-ink-secondary transition-colors hover:text-ink focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-border-focus'
                                        }
                                    >
                                        <Icon className="h-3.5 w-3.5" aria-hidden="true" />
                                        <span>{label}</span>
                                    </button>
                                );
                            })}
                        </div>
                    </div>
                </header>

                <main className="mx-auto max-w-5xl space-y-8 px-6 py-10">
                    <section className="space-y-3">
                        <div className="flex flex-wrap items-center gap-2">
                            <span className="inline-flex items-center gap-1.5 rounded-sm border border-border bg-surface px-2.5 py-1 text-xs font-medium text-published">
                                <CheckCircle2 className="h-3.5 w-3.5" aria-hidden="true" />
                                Published
                            </span>
                            <span className="inline-flex items-center gap-1.5 rounded-sm border border-border bg-surface px-2.5 py-1 text-xs font-medium text-draft">
                                <FileText className="h-3.5 w-3.5" aria-hidden="true" />
                                Draft
                            </span>
                            <span className="inline-flex items-center gap-1.5 rounded-sm border border-border bg-surface px-2.5 py-1 text-xs font-medium text-scheduled">
                                <Clock className="h-3.5 w-3.5" aria-hidden="true" />
                                Scheduled
                            </span>
                            <span className="inline-flex items-center gap-1.5 rounded-sm border border-border bg-surface px-2.5 py-1 text-xs font-medium text-ai">
                                <Sparkles className="h-3.5 w-3.5" aria-hidden="true" />
                                AI / MCP Ready
                            </span>
                        </div>

                        <div className="flex flex-col gap-4 sm:flex-row sm:items-end sm:justify-between">
                            <div className="space-y-1.5">
                                <h1 className="font-serif text-3xl font-semibold tracking-tight text-ink">
                                    {brand.name} Studio
                                </h1>
                                <p className="max-w-2xl text-sm leading-relaxed text-ink-secondary">
                                    Flat-file editorial workspace powered by Rust, Inertia v3, and
                                    React 19. Mounted cleanly under{' '}
                                    <code className="rounded-sm bg-subtle px-1.5 py-0.5 font-mono text-xs text-ink">
                                        {brand.cpPrefix}
                                    </code>{' '}
                                    with zero JavaScript shipped to public site visitors.
                                </p>
                            </div>

                            <button
                                type="button"
                                onClick={() =>
                                    toast.success(`${brand.name} Control Panel ready`, {
                                        description: `Running v${version} (${environment})`,
                                    })
                                }
                                className="inline-flex h-[var(--input-height)] shrink-0 items-center justify-center rounded-md bg-accent px-4 text-sm font-medium text-on-accent shadow-sm transition-colors hover:bg-accent-hover focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-border-focus"
                            >
                                Verify Studio Toast
                            </button>
                        </div>
                    </section>

                    <section className="grid gap-4 sm:grid-cols-3">
                        <article className="rounded-lg border border-border bg-surface p-5 shadow-sm">
                            <div className="flex items-center justify-between">
                                <h2 className="text-xs font-medium uppercase tracking-wider text-ink-muted">
                                    Control Panel
                                </h2>
                                <Layers className="h-4 w-4 text-accent" aria-hidden="true" />
                            </div>
                            <p className="mt-3 text-lg font-semibold text-ink">
                                Warm Studio Atelier
                            </p>
                            <p className="mt-1 text-xs leading-relaxed text-ink-secondary">
                                Three-layer CSS token architecture with automatic FOUC-free light
                                and dark obsidian surfaces.
                            </p>
                        </article>

                        <article className="rounded-lg border border-border bg-surface p-5 shadow-sm">
                            <div className="flex items-center justify-between">
                                <h2 className="text-xs font-medium uppercase tracking-wider text-ink-muted">
                                    Toolchain
                                </h2>
                                <CheckCircle2
                                    className="h-4 w-4 text-published"
                                    aria-hidden="true"
                                />
                            </div>
                            <p className="mt-3 font-mono text-lg font-semibold text-ink">
                                v{version}
                            </p>
                            <p className="mt-1 text-xs leading-relaxed text-ink-secondary">
                                Vite 8, React 19, TypeScript 5.9, Tailwind CSS v4, and Inertia v3
                                protocol verified end to end.
                            </p>
                        </article>

                        <article className="rounded-lg border border-border bg-surface p-5 shadow-sm">
                            <div className="flex items-center justify-between">
                                <h2 className="text-xs font-medium uppercase tracking-wider text-ink-muted">
                                    Agent Spectrum
                                </h2>
                                <Sparkles className="h-4 w-4 text-ai" aria-hidden="true" />
                            </div>
                            <p className="mt-3 text-lg font-semibold text-ink">
                                Isolated &amp; Auditable
                            </p>
                            <p className="mt-1 text-xs leading-relaxed text-ink-secondary">
                                Environment:{' '}
                                <span className="font-mono text-ink">{environment}</span>. MCP
                                traffic stays isolated from CP session cookies.
                            </p>
                        </article>
                    </section>
                </main>
            </div>
        </>
    );
}
