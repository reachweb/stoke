import * as React from 'react';
import { Head, Link, router, usePage } from '@inertiajs/react';
import {
    AlertCircle,
    AlertTriangle,
    CheckCircle2,
    Database,
    Globe2,
    Image as ImageIcon,
    KeyRound,
    Loader2,
    Lock,
    Palette,
    Plus,
    RefreshCw,
    ShieldCheck,
    Sparkles,
    Trash2,
    Users,
    Webhook,
    Wrench,
} from 'lucide-react';
import { toast } from 'sonner';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Kbd } from '@/components/ui/kbd';
import { Label } from '@/components/ui/label';
import { useSaveScope } from '@/hooks/useHotkeys';
import { StudioLayout } from '@/layouts/StudioLayout';
import { buildJsonHeaders, cpFetch } from '@/lib/csrf';
import { normalizeValidationErrors } from '@/lib/precognition';
import { applyBrandAccent, evaluateAccentContrast } from '@/lib/theme';
import { cn } from '@/lib/utils';
import type { SharedPageProps } from '@/types/inertia';
import type {
    SettingsIndexPayload,
    SettingsSiteDto,
    ValidationDiagnosticDto,
} from '@/types/schemaBuilder';

type SettingsPageProps = SharedPageProps & SettingsIndexPayload;

type SettingsTabKey =
    | 'general'
    | 'sites'
    | 'users'
    | 'presets'
    | 'mcp'
    | 'webhooks'
    | 'maintenance';

interface ValidationRunResult {
    valid: boolean;
    errorCount: number;
    warningCount: number;
    durationMs: number;
    checkedAt: string;
    diagnostics: ValidationDiagnosticDto[];
}

interface ReindexRunResult {
    indexedDocuments: number;
    durationMs: number;
    rebuiltAt: string;
    message: string;
}

const SETTINGS_NAV_GROUPS: Array<{
    label: string;
    items: Array<{ key: SettingsTabKey; label: string; icon: React.ComponentType<{ className?: string; strokeWidth?: number }> }>;
}> = [
    {
        label: 'Studio',
        items: [
            { key: 'general', label: 'General', icon: Palette },
            { key: 'sites', label: 'Sites', icon: Globe2 },
            { key: 'users', label: 'Users & roles', icon: Users },
            { key: 'presets', label: 'Image presets', icon: ImageIcon },
        ],
    },
    {
        label: 'Developers',
        items: [
            { key: 'mcp', label: 'MCP tokens', icon: KeyRound },
            { key: 'webhooks', label: 'Webhooks', icon: Webhook },
        ],
    },
    {
        label: 'System',
        items: [{ key: 'maintenance', label: 'Maintenance', icon: Wrench }],
    },
];

/**
 * Control Panel Brand Settings, Multi-Site, Image Presets & On-Demand Maintenance UI
 * (`T4.11`, Paraframe `frame:sct0gptdt2`).
 */
export default function SettingsIndexPage() {
    const props = usePage<SettingsPageProps>().props;
    const cpPrefix = props.brand?.cpPrefix?.replace(/\/+$/, '') || '/cp';
    const tokensUrl = `${cpPrefix}/settings/tokens`;

    const [activeTab, setActiveTab] = React.useState<SettingsTabKey>(() => {
        if (typeof window === 'undefined') return 'general';
        const raw = new URLSearchParams(window.location.search).get('tab');
        if (
            raw === 'general' ||
            raw === 'sites' ||
            raw === 'users' ||
            raw === 'presets' ||
            raw === 'mcp' ||
            raw === 'webhooks' ||
            raw === 'maintenance'
        ) {
            return raw;
        }
        return 'general';
    });
    const [brandName, setBrandName] = React.useState(props.brand.name);
    const [accentHex, setAccentHex] = React.useState(props.brand.accentHex);
    const [sites, setSites] = React.useState<SettingsSiteDto[]>(() => structuredClone(props.sites));
    const [saving, setSaving] = React.useState(false);
    const [fieldErrors, setFieldErrors] = React.useState<Record<string, string>>({});

    // On-demand Validate Project & Rebuild FTS5 states
    const [validating, setValidating] = React.useState(false);
    const [validationResult, setValidationResult] = React.useState<ValidationRunResult | null>(null);
    const [reindexing, setReindexing] = React.useState(false);
    const [reindexResult, setReindexResult] = React.useState<ReindexRunResult | null>(null);

    React.useEffect(() => {
        setBrandName(props.brand.name);
        setAccentHex(props.brand.accentHex);
        setSites(structuredClone(props.sites));
    }, [props.brand.accentHex, props.brand.name, props.sites]);

    const isDirty = React.useMemo(() => {
        if (brandName !== props.brand.name) return true;
        if (accentHex.toUpperCase() !== props.brand.accentHex.toUpperCase()) return true;
        return JSON.stringify(sites) !== JSON.stringify(props.sites);
    }, [accentHex, brandName, props.brand.accentHex, props.brand.name, props.sites, sites]);

    const contrast = React.useMemo(() => evaluateAccentContrast(accentHex), [accentHex]);

    const handleDiscard = () => {
        setBrandName(props.brand.name);
        setAccentHex(props.brand.accentHex);
        setSites(structuredClone(props.sites));
        setFieldErrors({});
        applyBrandAccent(props.brand.accentHex);
        toast('Discarded unsaved settings changes.');
    };

    const handleSave = React.useCallback(async () => {
        if (saving || !isDirty) return;
        setSaving(true);
        setFieldErrors({});
        try {
            const resp = await cpFetch(props.saveUrl, {
                method: 'PUT',
                credentials: 'same-origin',
                headers: buildJsonHeaders(),
                body: JSON.stringify({
                    brandName: brandName.trim(),
                    accentHex: accentHex.trim(),
                    sites: sites.map((s) => ({
                        handle: s.handle,
                        name: s.name,
                        locale: s.locale,
                        urlPrefix: s.urlPrefix,
                        url: s.url ?? '',
                        isDefault: s.isDefault,
                        fallbackSite: s.fallbackSite ?? null,
                    })),
                }),
            });
            const body = (await resp.json().catch(() => ({}))) as {
                ok?: boolean;
                message?: string;
                errors?: Record<string, unknown>;
            };
            if (!resp.ok) {
                if (body.errors) {
                    setFieldErrors(normalizeValidationErrors(body.errors));
                }
                toast.error(body.message || `Failed to save settings (${resp.status}).`);
                return;
            }
            applyBrandAccent(accentHex.trim());
            toast.success(body.message || 'Settings saved and reloaded.');
            router.reload();
        } catch {
            toast.error('Network error while saving settings.');
        } finally {
            setSaving(false);
        }
    }, [accentHex, brandName, isDirty, props.saveUrl, saving, sites]);

    useSaveScope({
        scopeId: 'settings-index',
        priority: 1,
        isDirty,
        isSaving: saving,
        enabled: true,
        onSave: () => {
            void handleSave();
        },
    });

    const runValidateProject = async () => {
        if (validating) return;
        setValidating(true);
        try {
            const resp = await cpFetch(props.maintenance.validateUrl, {
                method: 'POST',
                credentials: 'same-origin',
                headers: buildJsonHeaders(),
            });
            const body = (await resp.json().catch(() => ({}))) as ValidationRunResult & {
                ok?: boolean;
                message?: string;
            };
            if (!resp.ok) {
                toast.error(body.message || `Validation failed (${resp.status}).`);
                return;
            }
            setValidationResult(body);
            if (body.valid && body.warningCount === 0) {
                toast.success(`Project validated cleanly (${body.durationMs} ms).`);
            } else if (body.valid) {
                toast.success(
                    `Project valid with ${body.warningCount} ${body.warningCount === 1 ? 'warning' : 'warnings'}.`,
                );
            } else {
                toast.error(
                    `Validation found ${body.errorCount} ${body.errorCount === 1 ? 'error' : 'errors'}.`,
                );
            }
        } catch {
            toast.error('Network error while running Project Validator.');
        } finally {
            setValidating(false);
        }
    };

    const runRebuildSearchIndex = async () => {
        if (reindexing) return;
        setReindexing(true);
        try {
            const resp = await cpFetch(props.maintenance.reindexUrl, {
                method: 'POST',
                credentials: 'same-origin',
                headers: buildJsonHeaders(),
            });
            const body = (await resp.json().catch(() => ({}))) as ReindexRunResult & {
                ok?: boolean;
            };
            if (!resp.ok) {
                toast.error(body.message || `Reindex failed (${resp.status}).`);
                return;
            }
            setReindexResult(body);
            toast.success(body.message || 'Search index rebuilt.');
        } catch {
            toast.error('Network error while rebuilding FTS5 index.');
        } finally {
            setReindexing(false);
        }
    };

    const activeTabLabel =
        SETTINGS_NAV_GROUPS.flatMap((g) => g.items).find((i) => i.key === activeTab)?.label ??
        'General';

    const renderMaintenanceCards = () => (
        <div className="space-y-4">
            <div className="grid gap-4 md:grid-cols-2">
                {/* Validate Project Card */}
                <div className="flex flex-col justify-between gap-4 rounded-xl border border-border bg-surface p-5">
                    <div className="space-y-1.5">
                        <div className="flex items-center gap-2">
                            <ShieldCheck className="h-4 w-4 text-ink-secondary" strokeWidth={1.75} />
                            <h3 className="text-[14px] font-semibold text-ink">Validate Project</h3>
                        </div>
                        <p className="text-[12.5px] text-ink-secondary">
                            Runs <code className="font-mono text-[11.5px]">ProjectValidator</code>{' '}
                            across all YAML schemas, frontmatter, backlinks, media references, and
                            MiniJinja templates.
                        </p>
                    </div>

                    <div className="flex items-center justify-between gap-3 border-t border-border pt-3">
                        <div className="text-[12px] text-ink-muted">
                            {validationResult ? (
                                validationResult.valid ? (
                                    <span className="inline-flex items-center gap-1.5 font-medium text-published">
                                        <CheckCircle2 className="h-3.5 w-3.5" />
                                        <span>
                                            0 errors · {validationResult.warningCount} warnings (
                                            {validationResult.durationMs} ms)
                                        </span>
                                    </span>
                                ) : (
                                    <span className="inline-flex items-center gap-1.5 font-medium text-danger">
                                        <AlertCircle className="h-3.5 w-3.5" />
                                        <span>
                                            {validationResult.errorCount} errors ·{' '}
                                            {validationResult.warningCount} warnings
                                        </span>
                                    </span>
                                )
                            ) : (
                                <span>On-demand workspace health check</span>
                            )}
                        </div>
                        <Button
                            type="button"
                            variant="outline"
                            size="sm"
                            disabled={validating}
                            onClick={() => void runValidateProject()}
                            data-testid="btn-validate-project"
                            className="h-8 gap-1.5 shrink-0 text-[12px]"
                        >
                            {validating ? (
                                <Loader2 className="h-3.5 w-3.5 animate-spin" />
                            ) : (
                                <ShieldCheck className="h-3.5 w-3.5" />
                            )}
                            <span>{validating ? 'Validating…' : 'Run now'}</span>
                        </Button>
                    </div>
                </div>

                {/* Rebuild FTS5 Search Index Card */}
                <div className="flex flex-col justify-between gap-4 rounded-xl border border-border bg-surface p-5">
                    <div className="space-y-1.5">
                        <div className="flex items-center gap-2">
                            <Database className="h-4 w-4 text-ink-secondary" strokeWidth={1.75} />
                            <h3 className="text-[14px] font-semibold text-ink">
                                Rebuild FTS5 Search Index
                            </h3>
                        </div>
                        <p className="text-[12.5px] text-ink-secondary">
                            Re-indexes every collection entry and taxonomy term into the SQLite FTS5
                            full-text index powering <kbd className="font-mono">⌘K</kbd>.
                        </p>
                    </div>

                    <div className="flex items-center justify-between gap-3 border-t border-border pt-3">
                        <div className="text-[12px] text-ink-muted">
                            {reindexResult ? (
                                <span
                                    data-testid="reindex-result"
                                    className="inline-flex items-center gap-1.5 font-medium text-published"
                                >
                                    <CheckCircle2 className="h-3.5 w-3.5" />
                                    <span>
                                        {reindexResult.indexedDocuments} indexed (
                                        {reindexResult.durationMs} ms)
                                    </span>
                                </span>
                            ) : (
                                <span className="tabular-nums">
                                    {props.maintenance.entriesCount + props.maintenance.termsCount}{' '}
                                    searchable documents
                                </span>
                            )}
                        </div>
                        <Button
                            type="button"
                            variant="outline"
                            size="sm"
                            disabled={reindexing}
                            onClick={() => void runRebuildSearchIndex()}
                            data-testid="btn-rebuild-fts5"
                            className="h-8 gap-1.5 shrink-0 text-[12px]"
                        >
                            {reindexing ? (
                                <Loader2 className="h-3.5 w-3.5 animate-spin" />
                            ) : (
                                <RefreshCw className="h-3.5 w-3.5" />
                            )}
                            <span>{reindexing ? 'Rebuilding…' : 'Rebuild'}</span>
                        </Button>
                    </div>
                </div>
            </div>

            {/* Expandable Inline Validation Diagnostics Table */}
            {validationResult && validationResult.diagnostics.length > 0 && (
                <div
                    data-testid="validation-diagnostics"
                    className="overflow-hidden rounded-xl border border-border bg-surface"
                >
                    <div className="flex items-center justify-between border-b border-border bg-subtle/40 px-4 py-2.5 text-[12px]">
                        <span className="font-semibold text-ink">
                            Validation diagnostics ({validationResult.diagnostics.length})
                        </span>
                        <span className="font-mono text-[11px] text-ink-muted">
                            {validationResult.errorCount} errors · {validationResult.warningCount}{' '}
                            warnings
                        </span>
                    </div>
                    <ul className="divide-y divide-border max-h-72 overflow-y-auto">
                        {validationResult.diagnostics.map((d, idx) => (
                            <li key={idx} className="flex items-start gap-3 px-4 py-3 text-[12.5px]">
                                {d.severity === 'error' ? (
                                    <AlertCircle className="mt-0.5 h-4 w-4 shrink-0 text-danger" />
                                ) : (
                                    <AlertTriangle className="mt-0.5 h-4 w-4 shrink-0 text-draft" />
                                )}
                                <div className="min-w-0 flex-1 space-y-0.5">
                                    <div className="flex flex-wrap items-center gap-2">
                                        <code className="font-mono text-[11.5px] font-medium text-ink">
                                            {d.file}
                                        </code>
                                        {d.fieldPath && (
                                            <code className="rounded-xs bg-subtle px-1.5 py-0.5 font-mono text-[10.5px] text-ink-muted">
                                                {d.fieldPath}
                                            </code>
                                        )}
                                    </div>
                                    <p className="text-ink-secondary">{d.message}</p>
                                    {d.fixHint && (
                                        <p className="text-[11.5px] text-ink-muted">{d.fixHint}</p>
                                    )}
                                </div>
                            </li>
                        ))}
                    </ul>
                </div>
            )}
        </div>
    );

    return (
        <>
            <Head title={`Settings · ${activeTabLabel}`} />

            <StudioLayout
                activeSection="settings"
                noMainScroll
                contentClassName="p-0"
                breadcrumbs={[{ label: 'Settings' }, { label: activeTabLabel }]}
                topBarActions={
                    <div className="flex items-center gap-2">
                        {isDirty && (
                            <>
                                <span className="hidden items-center gap-1.5 text-[12px] text-ink-muted sm:inline-flex">
                                    <span
                                        className="h-1.5 w-1.5 rounded-full bg-signal"
                                        aria-hidden="true"
                                    />
                                    <span>Unsaved changes</span>
                                </span>
                                <Button
                                    type="button"
                                    variant="ghost"
                                    size="sm"
                                    disabled={saving}
                                    onClick={handleDiscard}
                                    className="h-8 px-2.5 text-[12px] text-ink-secondary"
                                >
                                    Discard
                                </Button>
                            </>
                        )}
                        <Button
                            type="button"
                            size="sm"
                            disabled={saving || !isDirty}
                            onClick={() => void handleSave()}
                            className="h-8 gap-2 text-[12.5px]"
                        >
                            <span>{saving ? 'Saving…' : 'Save changes'}</span>
                            <Kbd className="border-on-accent/25 bg-on-accent/15 text-on-accent">
                                ⌘S
                            </Kbd>
                        </Button>
                    </div>
                }
            >
                <div className="flex h-[calc(100vh-52px)] w-full overflow-hidden">
                    {/* Grouped Secondary Left Rail (`frame:sct0gptdt2`) */}
                    <aside className="hidden w-[228px] shrink-0 flex-col gap-5 overflow-y-auto border-r border-border bg-canvas/50 p-4 md:flex">
                        {SETTINGS_NAV_GROUPS.map((group) => (
                            <div key={group.label} className="space-y-1">
                                <div className="px-2.5 text-[10.5px] font-semibold uppercase tracking-[0.06em] text-ink-muted">
                                    {group.label}
                                </div>
                                <div className="space-y-0.5">
                                    {group.items.map((item) => {
                                        const Icon = item.icon;
                                        const active = activeTab === item.key;
                                        if (item.key === 'mcp') {
                                            return (
                                                <Link
                                                    key={item.key}
                                                    href={tokensUrl}
                                                    className="flex w-full items-center gap-2.5 rounded-sm px-2.5 py-1.5 text-left text-[13px] text-ink-secondary transition-colors hover:bg-subtle hover:text-ink"
                                                >
                                                    <Icon
                                                        className="h-3.5 w-3.5 shrink-0 text-ink-muted"
                                                        strokeWidth={1.75}
                                                    />
                                                    <span className="truncate">{item.label}</span>
                                                </Link>
                                            );
                                        }
                                        return (
                                            <button
                                                key={item.key}
                                                type="button"
                                                onClick={() => setActiveTab(item.key)}
                                                aria-current={active ? 'page' : undefined}
                                                className={cn(
                                                    'flex w-full items-center gap-2.5 rounded-sm px-2.5 py-1.5 text-left text-[13px] transition-colors cursor-pointer',
                                                    active
                                                        ? 'bg-subtle font-medium text-ink'
                                                        : 'text-ink-secondary hover:bg-subtle hover:text-ink',
                                                )}
                                            >
                                                <Icon
                                                    className={cn(
                                                        'h-3.5 w-3.5 shrink-0',
                                                        active ? 'text-signal-strong' : 'text-ink-muted',
                                                    )}
                                                    strokeWidth={1.75}
                                                />
                                                <span className="truncate">{item.label}</span>
                                            </button>
                                        );
                                    })}
                                </div>
                            </div>
                        ))}
                    </aside>

                    {/* Main Settings Content Canvas */}
                    <div className="flex-1 min-w-0 overflow-y-auto bg-canvas">
                        <div className="mx-auto max-w-[820px] space-y-6 px-6 py-7">
                            {/* Mobile Tab Switcher */}
                            <div className="flex flex-wrap gap-1.5 md:hidden">
                                {SETTINGS_NAV_GROUPS.flatMap((g) => g.items).map((item) =>
                                    item.key === 'mcp' ? (
                                        <Link
                                            key={item.key}
                                            href={tokensUrl}
                                            className="rounded-sm border border-border bg-surface px-2.5 py-1 text-[12px] font-medium text-ink-secondary"
                                        >
                                            {item.label}
                                        </Link>
                                    ) : (
                                        <button
                                            key={item.key}
                                            type="button"
                                            onClick={() => setActiveTab(item.key)}
                                            className={cn(
                                                'rounded-sm border px-2.5 py-1 text-[12px] font-medium cursor-pointer',
                                                activeTab === item.key
                                                    ? 'border-border-accent-soft bg-accent-soft text-ink font-medium'
                                                    : 'border-border bg-surface text-ink-secondary',
                                            )}
                                        >
                                            {item.label}
                                        </button>
                                    ),
                                )}
                            </div>

                            {activeTab === 'general' && (
                                <>
                                    <div className="space-y-1">
                                        <h1 className="text-[22px] font-semibold tracking-[-0.02em] text-ink">
                                            General
                                        </h1>
                                        <p className="text-[13px] text-ink-secondary">
                                            White-label studio identity, brand accent token, and
                                            workspace configuration stored in{' '}
                                            <code className="font-mono text-[12px] text-ink">
                                                {props.maintenance.configPath}
                                            </code>
                                            .
                                        </p>
                                    </div>

                                    {/* Brand Configuration Card */}
                                    <section className="rounded-xl border border-border bg-surface p-5 space-y-5">
                                        <div className="space-y-0.5">
                                            <h2 className="text-[14.5px] font-semibold text-ink">
                                                Brand &amp; Studio Identity
                                            </h2>
                                            <p className="text-[12.5px] text-ink-muted">
                                                Customize the studio name and primary accent color
                                                shown across the Control Panel.
                                            </p>
                                        </div>

                                        <div className="grid gap-5 sm:grid-cols-2">
                                            <div className="space-y-1.5">
                                                <Label htmlFor="settings-brand-name">
                                                    Brand name
                                                </Label>
                                                <Input
                                                    id="settings-brand-name"
                                                    value={brandName}
                                                    onChange={(e) => setBrandName(e.target.value)}
                                                    placeholder="Stoke"
                                                />
                                                {fieldErrors.brandName && (
                                                    <p className="text-xs text-danger">
                                                        {fieldErrors.brandName}
                                                    </p>
                                                )}
                                            </div>

                                            <div className="space-y-1.5">
                                                <Label htmlFor="settings-cp-prefix">
                                                    Control Panel path
                                                </Label>
                                                <div className="relative">
                                                    <Input
                                                        id="settings-cp-prefix"
                                                        value={props.brand.cpPrefix}
                                                        readOnly
                                                        disabled
                                                        className="pr-8 font-mono text-[12.5px]"
                                                    />
                                                    <Lock
                                                        className="pointer-events-none absolute right-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-ink-muted"
                                                        aria-hidden="true"
                                                    />
                                                </div>
                                                <p className="text-[11.5px] text-ink-muted">
                                                    Configured at boot in{' '}
                                                    <code className="font-mono">
                                                        brand.cp_prefix
                                                    </code>
                                                    .
                                                </p>
                                            </div>
                                        </div>

                                        {/* Accent Color Picker + Presets + Live WCAG AA Contrast Badge */}
                                        <div className="space-y-2.5 border-t border-border pt-4">
                                            <div className="flex flex-wrap items-center justify-between gap-2">
                                                <Label htmlFor="settings-accent-hex">
                                                    Accent color
                                                </Label>
                                                <span
                                                    data-testid="accent-contrast-badge"
                                                    className={cn(
                                                        'inline-flex items-center gap-1.5 rounded-xs border px-2 py-0.5 text-[11px] font-medium tabular-nums',
                                                        !contrast.valid
                                                            ? 'border-danger-border bg-danger-soft text-danger'
                                                            : contrast.passesAa
                                                              ? 'border-published/30 bg-published/10 text-published'
                                                              : 'border-warning-border bg-warning-soft text-draft',
                                                    )}
                                                >
                                                    {contrast.valid ? (
                                                        <>
                                                            <span>{contrast.ratioLabel}</span>
                                                            <span>·</span>
                                                            <span>
                                                                {contrast.passesAa
                                                                    ? 'WCAG AA pass'
                                                                    : 'Low contrast on white'}
                                                            </span>
                                                        </>
                                                    ) : (
                                                        <span>Invalid hex (#RRGGBB)</span>
                                                    )}
                                                </span>
                                            </div>

                                            <div className="flex flex-wrap items-center gap-3">
                                                <div className="flex items-center gap-2">
                                                    <span
                                                        aria-hidden="true"
                                                        style={{
                                                            backgroundColor: contrast.valid
                                                                ? accentHex
                                                                : undefined,
                                                        }}
                                                        className="h-9 w-9 shrink-0 rounded-md border border-border shadow-2xs"
                                                    />
                                                    <Input
                                                        id="settings-accent-hex"
                                                        value={accentHex}
                                                        onChange={(e) => {
                                                            const next = e.target.value;
                                                            setAccentHex(next);
                                                            applyBrandAccent(next);
                                                        }}
                                                        className="w-32 font-mono text-[12.5px] uppercase"
                                                    />
                                                </div>

                                                <div className="flex flex-wrap items-center gap-1.5">
                                                    {props.brand.accentPresets.map((preset) => {
                                                        const selected =
                                                            preset.toUpperCase() ===
                                                            accentHex.trim().toUpperCase();
                                                        return (
                                                            <button
                                                                key={preset}
                                                                type="button"
                                                                title={preset}
                                                                aria-label={`Use accent ${preset}`}
                                                                onClick={() => {
                                                                    setAccentHex(preset);
                                                                    applyBrandAccent(preset);
                                                                }}
                                                                style={{ backgroundColor: preset }}
                                                                className={cn(
                                                                    'h-6 w-6 rounded-full border border-border transition-transform hover:scale-110 cursor-pointer',
                                                                    selected &&
                                                                        'ring-2 ring-ink ring-offset-2 ring-offset-surface',
                                                                )}
                                                            />
                                                        );
                                                    })}
                                                </div>
                                            </div>
                                            {fieldErrors.accentHex && (
                                                <p className="text-xs text-danger">
                                                    {fieldErrors.accentHex}
                                                </p>
                                            )}
                                        </div>
                                    </section>

                                    {/* Sites Overview Table */}
                                    <section className="overflow-hidden rounded-xl border border-border bg-surface">
                                        <div className="flex items-center justify-between border-b border-border px-5 py-3.5">
                                            <div>
                                                <h2 className="text-[14.5px] font-semibold text-ink">
                                                    Sites ({sites.length})
                                                </h2>
                                                <p className="text-[12px] text-ink-muted">
                                                    Configured locales and URL mount prefixes.
                                                </p>
                                            </div>
                                            <Button
                                                type="button"
                                                variant="outline"
                                                size="sm"
                                                onClick={() => setActiveTab('sites')}
                                                className="h-7 text-[12px]"
                                            >
                                                Manage sites
                                            </Button>
                                        </div>
                                        <table className="w-full border-collapse text-left text-[13px]">
                                            <thead>
                                                <tr className="border-b border-border bg-subtle/40 text-[11px] font-semibold uppercase tracking-[0.05em] text-ink-muted">
                                                    <th className="px-5 py-2">Site</th>
                                                    <th className="px-4 py-2">Locale</th>
                                                    <th className="px-4 py-2">Prefix</th>
                                                    <th className="px-5 py-2 text-right">Domain</th>
                                                </tr>
                                            </thead>
                                            <tbody className="divide-y divide-border">
                                                {sites.map((site) => (
                                                    <tr key={site.handle}>
                                                        <td className="px-5 py-2.5">
                                                            <div className="flex items-center gap-2">
                                                                <span className="font-medium text-ink">
                                                                    {site.name}
                                                                </span>
                                                                {site.isDefault && (
                                                                    <span className="rounded-xs border border-border bg-subtle px-1.5 py-0.5 text-[10px] font-semibold text-ink-secondary">
                                                                        Default
                                                                    </span>
                                                                )}
                                                            </div>
                                                        </td>
                                                        <td className="px-4 py-2.5 font-mono text-[12px] text-ink-secondary">
                                                            {site.locale}
                                                        </td>
                                                        <td className="px-4 py-2.5 font-mono text-[12px] text-ink-secondary">
                                                            {site.urlPrefix}
                                                        </td>
                                                        <td className="px-5 py-2.5 text-right font-mono text-[12px] text-ink-muted">
                                                            {site.domain}
                                                        </td>
                                                    </tr>
                                                ))}
                                            </tbody>
                                        </table>
                                    </section>

                                    {/* Maintenance Actions Right Below (`frame:sct0gptdt2`) */}
                                    <section className="space-y-3">
                                        <h2 className="text-[11.5px] font-semibold uppercase tracking-[0.06em] text-ink-muted">
                                            System Maintenance
                                        </h2>
                                        {renderMaintenanceCards()}
                                    </section>
                                </>
                            )}

                            {activeTab === 'sites' && (
                                <section className="space-y-4">
                                    <div className="flex items-center justify-between gap-4">
                                        <div>
                                            <h1 className="text-[22px] font-semibold tracking-[-0.02em] text-ink">
                                                Sites &amp; Locales
                                            </h1>
                                            <p className="text-[13px] text-ink-secondary">
                                                Multi-site domains, locale codes, and URL prefixes
                                                persisted in <code className="font-mono">config/stoke.yaml</code>.
                                            </p>
                                        </div>
                                        <Button
                                            type="button"
                                            variant="outline"
                                            size="sm"
                                            onClick={() =>
                                                setSites((prev) => [
                                                    ...prev,
                                                    {
                                                        handle: `site_${prev.length + 1}`,
                                                        name: `Site ${prev.length + 1}`,
                                                        locale: 'en',
                                                        urlPrefix: `/site-${prev.length + 1}`,
                                                        url: '',
                                                        domain: 'localhost',
                                                        isDefault: prev.length === 0,
                                                        fallbackSite: prev[0]?.handle ?? null,
                                                    },
                                                ])
                                            }
                                            className="h-8 gap-1.5 text-[12px]"
                                        >
                                            <Plus className="h-3.5 w-3.5" />
                                            <span>Add site</span>
                                        </Button>
                                    </div>

                                    {fieldErrors.sites && (
                                        <p className="rounded-md border border-danger-border bg-danger-soft px-3 py-2 text-xs text-danger">
                                            {fieldErrors.sites}
                                        </p>
                                    )}

                                    <div className="space-y-3">
                                        {sites.map((site, idx) => (
                                            <div
                                                key={idx}
                                                className="rounded-xl border border-border bg-surface p-4 space-y-3"
                                            >
                                                <div className="flex items-center justify-between gap-2">
                                                    <div className="flex items-center gap-2">
                                                        <input
                                                            type="radio"
                                                            name="default-site"
                                                            checked={site.isDefault}
                                                            onChange={() =>
                                                                setSites((prev) =>
                                                                    prev.map((s, i) => ({
                                                                        ...s,
                                                                        isDefault: i === idx,
                                                                    })),
                                                                )
                                                            }
                                                            aria-label={`Set ${site.name} as default site`}
                                                            className="accent-signal"
                                                        />
                                                        <span className="text-[13px] font-semibold text-ink">
                                                            {site.name || site.handle}
                                                        </span>
                                                        {site.isDefault && (
                                                            <span className="rounded-xs border border-border bg-subtle px-1.5 py-0.5 text-[10px] font-semibold text-ink-secondary">
                                                                Default
                                                            </span>
                                                        )}
                                                    </div>
                                                    {sites.length > 1 && !site.isDefault && (
                                                        <button
                                                            type="button"
                                                            onClick={() =>
                                                                setSites((prev) =>
                                                                    prev.filter((_, i) => i !== idx),
                                                                )
                                                            }
                                                            aria-label={`Remove ${site.name}`}
                                                            className="inline-flex h-7 w-7 items-center justify-center rounded-xs text-ink-muted hover:bg-danger-soft hover:text-danger cursor-pointer"
                                                        >
                                                            <Trash2 className="h-3.5 w-3.5" />
                                                        </button>
                                                    )}
                                                </div>

                                                <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
                                                    <div className="space-y-1">
                                                        <Label className="text-[11.5px]">Name</Label>
                                                        <Input
                                                            value={site.name}
                                                            onChange={(e) =>
                                                                setSites((prev) =>
                                                                    prev.map((s, i) =>
                                                                        i === idx
                                                                            ? {
                                                                                  ...s,
                                                                                  name: e.target
                                                                                      .value,
                                                                              }
                                                                            : s,
                                                                    ),
                                                                )
                                                            }
                                                            className="h-8 text-[12.5px]"
                                                        />
                                                    </div>
                                                    <div className="space-y-1">
                                                        <Label className="text-[11.5px]">Handle</Label>
                                                        <Input
                                                            value={site.handle}
                                                            onChange={(e) =>
                                                                setSites((prev) =>
                                                                    prev.map((s, i) =>
                                                                        i === idx
                                                                            ? {
                                                                                  ...s,
                                                                                  handle: e.target
                                                                                      .value,
                                                                              }
                                                                            : s,
                                                                    ),
                                                                )
                                                            }
                                                            className="h-8 font-mono text-[12px]"
                                                        />
                                                    </div>
                                                    <div className="space-y-1">
                                                        <Label className="text-[11.5px]">Locale</Label>
                                                        <Input
                                                            value={site.locale}
                                                            onChange={(e) =>
                                                                setSites((prev) =>
                                                                    prev.map((s, i) =>
                                                                        i === idx
                                                                            ? {
                                                                                  ...s,
                                                                                  locale: e.target
                                                                                      .value,
                                                                              }
                                                                            : s,
                                                                    ),
                                                                )
                                                            }
                                                            className="h-8 font-mono text-[12px]"
                                                        />
                                                    </div>
                                                    <div className="space-y-1">
                                                        <Label className="text-[11.5px]">
                                                            URL Prefix
                                                        </Label>
                                                        <Input
                                                            value={site.urlPrefix}
                                                            onChange={(e) =>
                                                                setSites((prev) =>
                                                                    prev.map((s, i) =>
                                                                        i === idx
                                                                            ? {
                                                                                  ...s,
                                                                                  urlPrefix:
                                                                                      e.target
                                                                                          .value,
                                                                              }
                                                                            : s,
                                                                    ),
                                                                )
                                                            }
                                                            className="h-8 font-mono text-[12px]"
                                                        />
                                                    </div>
                                                </div>
                                            </div>
                                        ))}
                                    </div>
                                </section>
                            )}

                            {activeTab === 'users' && (
                                <section className="space-y-5">
                                    <div>
                                        <h1 className="text-[22px] font-semibold tracking-[-0.02em] text-ink">
                                            Users &amp; Roles
                                        </h1>
                                        <p className="text-[13px] text-ink-secondary">
                                            Operational accounts and fail-closed RBAC permission
                                            roles stored in SQL.
                                        </p>
                                    </div>

                                    <div className="overflow-hidden rounded-xl border border-border bg-surface">
                                        <div className="border-b border-border px-5 py-3 text-[13px] font-semibold text-ink">
                                            Users ({props.users.length})
                                        </div>
                                        <ul className="divide-y divide-border">
                                            {props.users.map((u) => (
                                                <li
                                                    key={u.id}
                                                    className="flex items-center justify-between gap-3 px-5 py-3"
                                                >
                                                    <div className="flex items-center gap-3 min-w-0">
                                                        <span className="grid h-8 w-8 shrink-0 place-items-center rounded-full bg-subtle font-semibold text-[11.5px] text-ink">
                                                            {u.initials}
                                                        </span>
                                                        <div className="min-w-0">
                                                            <div className="truncate text-[13px] font-medium text-ink">
                                                                {u.name}
                                                            </div>
                                                            <div className="truncate text-[12px] text-ink-muted">
                                                                {u.email}
                                                            </div>
                                                        </div>
                                                    </div>
                                                    <div className="flex flex-wrap items-center gap-1.5">
                                                        {u.isSuperAdmin && (
                                                            <span className="rounded-xs border border-border bg-subtle px-2 py-0.5 text-[11px] font-medium text-ink-secondary">
                                                                Super Admin
                                                            </span>
                                                        )}
                                                        {u.roles.map((r) => (
                                                            <span
                                                                key={r}
                                                                className="rounded-xs border border-border bg-subtle px-2 py-0.5 text-[11px] text-ink-secondary"
                                                            >
                                                                {r}
                                                            </span>
                                                        ))}
                                                    </div>
                                                </li>
                                            ))}
                                        </ul>
                                    </div>

                                    <div className="overflow-hidden rounded-xl border border-border bg-surface">
                                        <div className="border-b border-border px-5 py-3 text-[13px] font-semibold text-ink">
                                            Roles ({props.roles.length})
                                        </div>
                                        <ul className="divide-y divide-border">
                                            {props.roles.map((r) => (
                                                <li key={r.id} className="space-y-1.5 px-5 py-3">
                                                    <div className="flex items-center gap-2">
                                                        <span className="text-[13px] font-semibold text-ink">
                                                            {r.title}
                                                        </span>
                                                        <code className="font-mono text-[11px] text-ink-muted">
                                                            {r.handle}
                                                        </code>
                                                    </div>
                                                    <div className="flex flex-wrap gap-1">
                                                        {r.permissions.map((perm) => (
                                                            <code
                                                                key={perm}
                                                                className="rounded-xs border border-border bg-subtle/60 px-1.5 py-0.5 font-mono text-[10.5px] text-ink-secondary"
                                                            >
                                                                {perm}
                                                            </code>
                                                        ))}
                                                    </div>
                                                </li>
                                            ))}
                                        </ul>
                                    </div>
                                </section>
                            )}

                            {activeTab === 'presets' && (
                                <section className="space-y-5">
                                    <div>
                                        <h1 className="text-[22px] font-semibold tracking-[-0.02em] text-ink">
                                            Image Presets &amp; Media Limits
                                        </h1>
                                        <p className="text-[13px] text-ink-secondary">
                                            Named transform presets served via{' '}
                                            <code className="font-mono">{'/img/{preset}/...'}</code>{' '}
                                            using pure-Rust <code className="font-mono">fast_image_resize</code>.
                                        </p>
                                    </div>

                                    <div className="grid gap-3 sm:grid-cols-3">
                                        <div className="rounded-lg border border-border bg-surface p-4">
                                            <div className="text-[11px] uppercase tracking-[0.05em] text-ink-muted">
                                                Max Upload Size
                                            </div>
                                            <div className="mt-1 font-mono text-[18px] font-semibold text-ink">
                                                {props.media.maxUploadLabel}
                                            </div>
                                        </div>
                                        <div className="rounded-lg border border-border bg-surface p-4">
                                            <div className="text-[11px] uppercase tracking-[0.05em] text-ink-muted">
                                                Max Dimensions
                                            </div>
                                            <div className="mt-1 font-mono text-[18px] font-semibold text-ink">
                                                {props.media.maxWidth} × {props.media.maxHeight}
                                            </div>
                                        </div>
                                        <div className="rounded-lg border border-border bg-surface p-4">
                                            <div className="text-[11px] uppercase tracking-[0.05em] text-ink-muted">
                                                Allowed MIME Types
                                            </div>
                                            <div className="mt-1 font-mono text-[18px] font-semibold text-ink">
                                                {props.media.allowedMimeTypes.length}
                                            </div>
                                        </div>
                                    </div>

                                    <div className="overflow-hidden rounded-xl border border-border bg-surface">
                                        <table className="w-full border-collapse text-left text-[13px]">
                                            <thead>
                                                <tr className="border-b border-border bg-subtle/40 text-[11px] font-semibold uppercase tracking-[0.05em] text-ink-muted">
                                                    <th className="px-5 py-2.5">Preset</th>
                                                    <th className="px-4 py-2.5">Dimensions</th>
                                                    <th className="px-4 py-2.5">Fit</th>
                                                    <th className="px-4 py-2.5">Format</th>
                                                    <th className="px-5 py-2.5 text-right">Quality</th>
                                                </tr>
                                            </thead>
                                            <tbody className="divide-y divide-border">
                                                {props.media.presets.map((p) => (
                                                    <tr key={p.name}>
                                                        <td className="px-5 py-2.5 font-mono font-medium text-ink">
                                                            {p.name}
                                                        </td>
                                                        <td className="px-4 py-2.5 font-mono text-[12px] tabular-nums text-ink-secondary">
                                                            {p.width ?? 'auto'} × {p.height ?? 'auto'}
                                                        </td>
                                                        <td className="px-4 py-2.5 text-ink-secondary capitalize">
                                                            {p.fit}
                                                        </td>
                                                        <td className="px-4 py-2.5 font-mono text-[12px] uppercase text-ink-secondary">
                                                            {p.format}
                                                        </td>
                                                        <td className="px-5 py-2.5 text-right font-mono text-[12px] tabular-nums text-ink">
                                                            {p.quality}
                                                        </td>
                                                    </tr>
                                                ))}
                                            </tbody>
                                        </table>
                                    </div>
                                </section>
                            )}

                            {activeTab === 'mcp' && (
                                <section className="space-y-4">
                                    <div>
                                        <h1 className="text-[22px] font-semibold tracking-[-0.02em] text-ink">
                                            MCP Server &amp; Tokens
                                        </h1>
                                        <p className="text-[13px] text-ink-secondary">
                                            Fail-closed Streamable HTTP &amp; stdio Model Context
                                            Protocol configuration.
                                        </p>
                                    </div>

                                    <div className="rounded-xl border border-border bg-surface p-5 space-y-3 text-[13px]">
                                        <div className="flex items-center justify-between">
                                            <span className="text-ink-secondary">MCP Endpoint</span>
                                            <code className="font-mono text-ink">
                                                {props.mcp.httpPath}
                                            </code>
                                        </div>
                                        <div className="flex items-center justify-between">
                                            <span className="text-ink-secondary">
                                                Draft-only Agent Policy
                                            </span>
                                            <span className="inline-flex items-center gap-1 rounded-xs bg-ai-soft px-2 py-0.5 text-[11.5px] font-medium text-ai">
                                                <Sparkles className="h-3 w-3" />
                                                <span>
                                                    {props.mcp.draftOnlyPolicy
                                                        ? 'Enforced (AI Inbox)'
                                                        : 'Disabled'}
                                                </span>
                                            </span>
                                        </div>
                                        <div className="flex items-center justify-between">
                                            <span className="text-ink-secondary">
                                                Per-token Rate Limit
                                            </span>
                                            <span className="font-mono tabular-nums text-ink">
                                                {props.mcp.rateLimitPerMinute} req/min
                                            </span>
                                        </div>
                                        <div className="flex items-center justify-between border-t border-border pt-3">
                                            <span className="text-ink-secondary">
                                                Active PAT Tokens ({props.mcp.activeTokenCount})
                                            </span>
                                            <Button asChild variant="outline" size="sm" className="h-8">
                                                <Link href={tokensUrl}>Manage MCP tokens</Link>
                                            </Button>
                                        </div>
                                    </div>
                                </section>
                            )}

                            {activeTab === 'webhooks' && (
                                <section className="space-y-4">
                                    <div>
                                        <h1 className="text-[22px] font-semibold tracking-[-0.02em] text-ink">
                                            Webhooks
                                        </h1>
                                        <p className="text-[13px] text-ink-secondary">
                                            Outbound HMAC-SHA256 signed event deliveries with
                                            fail-closed SSRF protection (Phase 5).
                                        </p>
                                    </div>
                                    <div className="rounded-xl border border-dashed border-border bg-surface p-8 text-center text-[13px] text-ink-muted">
                                        Webhook subscription management and delivery logs ship in
                                        Phase 5 alongside Git sync &amp; AI Approval Inbox controls.
                                    </div>
                                </section>
                            )}

                            {activeTab === 'maintenance' && (
                                <section className="space-y-5">
                                    <div>
                                        <h1 className="text-[22px] font-semibold tracking-[-0.02em] text-ink">
                                            System Maintenance
                                        </h1>
                                        <p className="text-[13px] text-ink-secondary">
                                            Run full static workspace validation and rebuild the
                                            SQLite FTS5 search index on demand.
                                        </p>
                                    </div>

                                    <div className="grid grid-cols-2 gap-3 sm:grid-cols-5">
                                        {[
                                            { label: 'Entries', value: props.maintenance.entriesCount },
                                            { label: 'Terms', value: props.maintenance.termsCount },
                                            {
                                                label: 'Schemas',
                                                value: props.maintenance.blueprintsCount,
                                            },
                                            { label: 'Globals', value: props.maintenance.globalsCount },
                                            { label: 'Assets', value: props.maintenance.assetsCount },
                                        ].map((stat) => (
                                            <div
                                                key={stat.label}
                                                className="rounded-lg border border-border bg-surface p-3.5"
                                            >
                                                <div className="text-[11px] text-ink-muted">
                                                    {stat.label}
                                                </div>
                                                <div className="mt-1 font-mono text-[18px] font-semibold tabular-nums text-ink">
                                                    {stat.value}
                                                </div>
                                            </div>
                                        ))}
                                    </div>

                                    {renderMaintenanceCards()}
                                </section>
                            )}
                        </div>
                    </div>
                </div>
            </StudioLayout>
        </>
    );
}
