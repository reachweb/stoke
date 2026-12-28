/**
 * Control Panel Settings — AI Providers, Policy, Token Budget & Semantic Search
 * (`R8.1` Wave 6, Paraframe `frame:11lvduaw8u` light & `frame:ykplltfkyr` dark).
 *
 * Strictly secret-free: never renders API keys, masked keys, or credential inputs.
 * Persists non-secret toggles (`enabled`, `draftOnlyPolicy`, `modelTier`, `embeddingsEnabled`)
 * atomically to `config/stoke.yaml` via `PUT /cp/settings/ai` with live `ContentStore` reload.
 */

import * as React from 'react';
import { Head, router, usePage } from '@inertiajs/react';
import {
    AlertCircle,
    Check,
    CheckCircle2,
    Database,
    Loader2,
    RefreshCw,
} from 'lucide-react';
import { toast } from 'sonner';
import {
    SettingsDesktopNavRail,
    SettingsMobileNavBar,
} from '@/components/settings/SettingsNavRail';
import { Button } from '@/components/ui/button';
import { Kbd } from '@/components/ui/kbd';
import { Label } from '@/components/ui/label';
import { NativeSelect } from '@/components/ui/NativeSelect';
import { Switch } from '@/components/ui/switch';
import { useSaveScope } from '@/hooks/useHotkeys';
import { StudioLayout } from '@/layouts/StudioLayout';
import { buildJsonHeaders, cpFetch } from '@/lib/csrf';
import { normalizeValidationErrors } from '@/lib/precognition';
import { cn } from '@/lib/utils';
import type { SettingsAiPayload } from '@/types/ai';
import type { SharedPageProps } from '@/types/inertia';

type SettingsAiPageProps = SharedPageProps & SettingsAiPayload;

function formatTokenCount(n: number): string {
    if (!Number.isFinite(n) || n <= 0) return '0';
    return n.toLocaleString('en-US');
}

export default function SettingsAiPage() {
    const props = usePage<SettingsAiPageProps>().props;
    const {
        aiSettings,
        semanticSearch,
        lastSaved,
        configPath,
        saveUrl,
        reindexEmbeddingsUrl,
        settingsUrl,
        tokensUrl,
    } = props;

    const cpPrefix = props.brand?.cpPrefix?.replace(/\/+$/, '') || '/cp';
    const aiSettingsUrl = `${cpPrefix}/settings/ai`;
    const gitSettingsUrl = `${cpPrefix}/settings/git`;

    const [enabled, setEnabled] = React.useState(aiSettings.enabled);
    const [draftOnlyPolicy, setDraftOnlyPolicy] = React.useState(aiSettings.draftOnlyPolicy);
    const [modelTier, setModelTier] = React.useState<string>(aiSettings.modelTier || 'cheapest');
    const [embeddingsEnabled, setEmbeddingsEnabled] = React.useState(semanticSearch.enabled);

    const [indexedEntries, setIndexedEntries] = React.useState(semanticSearch.indexedEntries);
    const [totalEntries, setTotalEntries] = React.useState(semanticSearch.totalEntries);
    const [backendLabel, setBackendLabel] = React.useState(semanticSearch.backendLabel);
    const [lastSyncedLabel, setLastSyncedLabel] = React.useState<string | null>(
        semanticSearch.lastSyncedLabel,
    );

    const [saving, setSaving] = React.useState(false);
    const [reindexing, setReindexing] = React.useState(false);
    const [fieldErrors, setFieldErrors] = React.useState<Record<string, string>>({});
    const mountedRef = React.useRef(true);

    React.useEffect(() => {
        mountedRef.current = true;
        return () => {
            mountedRef.current = false;
        };
    }, []);

    // Split effect #1: sync editable form toggles ONLY when saved config props change.
    React.useEffect(() => {
        setEnabled(aiSettings.enabled);
        setDraftOnlyPolicy(aiSettings.draftOnlyPolicy);
        setModelTier(aiSettings.modelTier || 'cheapest');
        setEmbeddingsEnabled(semanticSearch.enabled);
    }, [
        aiSettings.draftOnlyPolicy,
        aiSettings.enabled,
        aiSettings.modelTier,
        semanticSearch.enabled,
    ]);

    // Split effect #2: sync read-only index stats without wiping dirty form toggles.
    React.useEffect(() => {
        setIndexedEntries(semanticSearch.indexedEntries);
        setTotalEntries(semanticSearch.totalEntries);
        setBackendLabel(semanticSearch.backendLabel);
        setLastSyncedLabel(semanticSearch.lastSyncedLabel);
    }, [
        semanticSearch.backendLabel,
        semanticSearch.indexedEntries,
        semanticSearch.lastSyncedLabel,
        semanticSearch.totalEntries,
    ]);

    const isDirty = React.useMemo(
        () =>
            enabled !== aiSettings.enabled ||
            draftOnlyPolicy !== aiSettings.draftOnlyPolicy ||
            modelTier !== (aiSettings.modelTier || 'cheapest') ||
            embeddingsEnabled !== semanticSearch.enabled,
        [
            aiSettings.draftOnlyPolicy,
            aiSettings.enabled,
            aiSettings.modelTier,
            draftOnlyPolicy,
            embeddingsEnabled,
            enabled,
            modelTier,
            semanticSearch.enabled,
        ],
    );

    const handleDiscard = () => {
        setEnabled(aiSettings.enabled);
        setDraftOnlyPolicy(aiSettings.draftOnlyPolicy);
        setModelTier(aiSettings.modelTier || 'cheapest');
        setEmbeddingsEnabled(semanticSearch.enabled);
        setFieldErrors({});
        toast('Discarded unsaved AI settings changes.');
    };

    const handleSave = React.useCallback(async () => {
        if (saving || !isDirty) return;
        const payload: Record<string, unknown> = {};
        if (enabled !== aiSettings.enabled) {
            payload.enabled = enabled;
        }
        if (draftOnlyPolicy !== aiSettings.draftOnlyPolicy) {
            payload.draftOnlyPolicy = draftOnlyPolicy;
        }
        if (modelTier !== (aiSettings.modelTier || 'cheapest')) {
            payload.modelTier = modelTier;
        }
        if (embeddingsEnabled !== semanticSearch.enabled) {
            payload.embeddingsEnabled = embeddingsEnabled;
        }
        if (Object.keys(payload).length === 0) return;

        setSaving(true);
        setFieldErrors({});
        try {
            const resp = await cpFetch(
                saveUrl,
                {
                    method: 'PUT',
                    credentials: 'same-origin',
                    headers: buildJsonHeaders(),
                    body: JSON.stringify(payload),
                },
                { cpPrefix },
            );
            if (!mountedRef.current) return;

            const body = (await resp.json().catch(() => ({}))) as {
                ok?: boolean;
                message?: string;
                ai?: {
                    enabled?: boolean;
                    draftOnlyPolicy?: boolean;
                    modelTier?: string;
                    embeddingsEnabled?: boolean;
                };
                envOverrides?: string[];
                errors?: Record<string, unknown>;
            };
            if (!resp.ok || !body.ok) {
                if (body.errors) {
                    setFieldErrors(normalizeValidationErrors(body.errors));
                }
                toast.error(body.message || `Failed to save AI settings (${resp.status}).`);
                return;
            }
            if (body.ai) {
                if (typeof body.ai.enabled === 'boolean') {
                    setEnabled(body.ai.enabled);
                }
                if (typeof body.ai.draftOnlyPolicy === 'boolean') {
                    setDraftOnlyPolicy(body.ai.draftOnlyPolicy);
                }
                if (typeof body.ai.modelTier === 'string' && body.ai.modelTier) {
                    setModelTier(body.ai.modelTier);
                }
                if (typeof body.ai.embeddingsEnabled === 'boolean') {
                    setEmbeddingsEnabled(body.ai.embeddingsEnabled);
                }
            }
            if (Array.isArray(body.envOverrides) && body.envOverrides.length > 0) {
                toast.warning(body.message || 'Saved, but environment overrides remain active.');
            } else {
                toast.success(body.message || 'AI settings saved and reloaded.');
            }
            router.reload();
        } catch {
            if (mountedRef.current) {
                toast.error('Network error while saving AI settings.');
            }
        } finally {
            if (mountedRef.current) {
                setSaving(false);
            }
        }
    }, [
        aiSettings.draftOnlyPolicy,
        aiSettings.enabled,
        aiSettings.modelTier,
        cpPrefix,
        draftOnlyPolicy,
        embeddingsEnabled,
        enabled,
        isDirty,
        modelTier,
        saveUrl,
        saving,
        semanticSearch.enabled,
    ]);

    useSaveScope({
        scopeId: 'settings-ai',
        priority: 1,
        isDirty,
        isSaving: saving,
        enabled: true,
        onSave: () => {
            void handleSave();
        },
    });

    // Reindex requires SAVED `ai.enabled && semanticSearch.enabled` (not unsaved toggles),
    // clean form state, and a configured embeddings provider.
    const embeddingsProviderConfigured = React.useMemo(() => {
        const row = aiSettings.providers.find((p) => p.capability === 'embeddings');
        return row ? row.configured : true;
    }, [aiSettings.providers]);

    const canReindexEmbeddings =
        !reindexing &&
        !isDirty &&
        aiSettings.enabled &&
        semanticSearch.enabled &&
        embeddingsProviderConfigured;

    const handleReindexEmbeddings = async () => {
        if (!canReindexEmbeddings) return;
        setReindexing(true);
        try {
            const resp = await cpFetch(
                reindexEmbeddingsUrl,
                {
                    method: 'POST',
                    credentials: 'same-origin',
                    headers: buildJsonHeaders(),
                    body: JSON.stringify({ semantic: true }),
                },
                { cpPrefix },
            );
            if (!mountedRef.current) return;

            const body = (await resp.json().catch(() => ({}))) as {
                ok?: boolean;
                indexedEntries?: number;
                totalEntries?: number;
                backendLabel?: string;
                lastSyncedLabel?: string;
                message?: string;
            };
            if (!resp.ok || !body.ok) {
                toast.error(body.message || `Embeddings reindex failed (${resp.status}).`);
                return;
            }
            if (typeof body.indexedEntries === 'number') setIndexedEntries(body.indexedEntries);
            if (typeof body.totalEntries === 'number') setTotalEntries(body.totalEntries);
            if (body.backendLabel) setBackendLabel(body.backendLabel);
            if (body.lastSyncedLabel) setLastSyncedLabel(body.lastSyncedLabel);
            toast.success(body.message || 'Reindexed semantic embeddings.');
        } catch {
            if (mountedRef.current) {
                toast.error('Network error while reindexing embeddings.');
            }
        } finally {
            if (mountedRef.current) {
                setReindexing(false);
            }
        }
    };

    const budgetLimit = aiSettings.dailyTokenBudget;
    const safeUsage =
        typeof aiSettings.dailyTokenUsage === 'number' && Number.isFinite(aiSettings.dailyTokenUsage)
            ? Math.max(0, aiSettings.dailyTokenUsage)
            : 0;
    const hasBudgetLimit = Boolean(budgetLimit && Number.isFinite(budgetLimit) && budgetLimit > 0);
    const budgetPercent = hasBudgetLimit
        ? Math.min(100, Math.max(0, Math.round((safeUsage / budgetLimit!) * 100)))
        : 0;
    const budgetExceeded = hasBudgetLimit && safeUsage >= budgetLimit!;
    const otherFieldErrors = Object.entries(fieldErrors).filter(([key]) => key !== 'modelTier');

    return (
        <>
            <Head title="Settings · AI" />

            <StudioLayout
                activeSection="settings"
                noMainScroll
                contentClassName="p-0"
                breadcrumbs={[
                    { label: 'Settings', href: settingsUrl },
                    { label: 'AI' },
                ]}
                topBarActions={
                    <div className="flex items-center gap-2.5">
                        <span className="hidden items-center rounded-sm border border-border bg-subtle px-2 py-0.5 font-mono text-[11px] text-ink-secondary sm:inline-flex">
                            {configPath || 'config/stoke.yaml'}
                        </span>
                        {isDirty ? (
                            <>
                                <span
                                    data-testid="settings-ai-dirty-indicator"
                                    className="hidden items-center gap-1.5 text-[12px] text-ink-muted sm:inline-flex"
                                >
                                    <span
                                        className="h-1.5 w-1.5 rounded-full bg-signal"
                                        aria-hidden="true"
                                    />
                                    <span>Unsaved</span>
                                </span>
                                <Button
                                    type="button"
                                    variant="ghost"
                                    size="sm"
                                    disabled={saving}
                                    onClick={handleDiscard}
                                    className="h-8 px-2 text-[12px] text-ink-secondary"
                                >
                                    Discard
                                </Button>
                            </>
                        ) : (
                            <span className="hidden items-center gap-1 text-[12px] text-ink-muted sm:inline-flex">
                                <CheckCircle2
                                    className="h-3.5 w-3.5 text-published"
                                    strokeWidth={1.75}
                                    aria-hidden="true"
                                />
                                <span>Saved</span>
                            </span>
                        )}
                        <Button
                            type="button"
                            size="sm"
                            disabled={saving || !isDirty}
                            data-testid="settings-ai-save-btn"
                            onClick={() => void handleSave()}
                            className="h-8 gap-2 text-[12.5px]"
                        >
                            <span>{saving ? 'Saving…' : 'Save'}</span>
                            <Kbd className="border-on-accent/25 bg-on-accent/15 text-on-accent">
                                ⌘S
                            </Kbd>
                        </Button>
                    </div>
                }
            >
                <div className="flex h-[calc(100vh-52px)] w-full overflow-hidden">
                    <SettingsDesktopNavRail
                        activeKey="ai"
                        settingsUrl={settingsUrl}
                        aiSettingsUrl={aiSettingsUrl}
                        tokensUrl={tokensUrl}
                        gitSettingsUrl={gitSettingsUrl}
                    />

                    {/* Main Settings Canvas */}
                    <div className="flex-1 min-w-0 overflow-y-auto bg-canvas">
                        <div className="mx-auto max-w-[880px] space-y-5 px-6 py-6">
                            <SettingsMobileNavBar
                                activeKey="ai"
                                settingsUrl={settingsUrl}
                                aiSettingsUrl={aiSettingsUrl}
                                tokensUrl={tokensUrl}
                                gitSettingsUrl={gitSettingsUrl}
                            />

                            {/* Page Header (`frame:11lvduaw8u`, `frame:ykplltfkyr`) */}
                            <header className="space-y-1.5">
                                <h1 className="text-[24px] font-semibold tracking-[-0.02em] text-ink leading-tight">
                                    AI providers &amp; search
                                </h1>
                                <p className="text-[13.5px] text-ink-secondary">
                                    What in-app AI may do, which providers it uses, and how entries
                                    are indexed for search.
                                </p>
                                {lastSaved && (
                                    <div className="flex flex-wrap items-center gap-2 pt-1 text-[12px] text-ink-muted">
                                        <span>
                                            Last saved {lastSaved.dateLabel} ·{' '}
                                            {lastSaved.relativeLabel} by {lastSaved.actor}
                                        </span>
                                        {lastSaved.commitHash && (
                                            <code className="rounded-sm border border-border bg-subtle px-1.5 py-0.5 font-mono text-[11px] text-ink-secondary">
                                                {lastSaved.commitHash}
                                            </code>
                                        )}
                                    </div>
                                )}
                            </header>

                            {otherFieldErrors.length > 0 && (
                                <div
                                    role="alert"
                                    data-testid="settings-ai-errors-banner"
                                    className="flex items-start gap-2 rounded-md border border-danger-border bg-danger-soft px-3.5 py-2.5 text-xs text-danger"
                                >
                                    <AlertCircle className="mt-0.5 h-3.5 w-3.5 shrink-0" aria-hidden="true" />
                                    <ul className="space-y-0.5">
                                        {otherFieldErrors.map(([field, msg]) => (
                                            <li key={field}>{msg}</li>
                                        ))}
                                    </ul>
                                </div>
                            )}

                            {/* Section 1: Status & policy */}
                            <section
                                aria-label="Status and policy"
                                className="grid gap-4 border-t border-border pt-5 lg:grid-cols-[230px_minmax(0,1fr)]"
                            >
                                <div className="space-y-1">
                                    <h2 className="text-[14px] font-semibold text-ink">
                                        Status &amp; policy
                                    </h2>
                                    <p className="text-[12.5px] leading-relaxed text-ink-muted">
                                        Controls built-in AI visibility, review safety, default
                                        model tier, and daily usage limits.
                                    </p>
                                </div>

                                <div className="divide-y divide-border overflow-hidden rounded-xl border border-border bg-surface">
                                    {/* Enable AI */}
                                    <div className="flex items-center justify-between gap-4 px-5 py-3.5">
                                        <div className="min-w-0 flex-1 space-y-0.5">
                                            <Label
                                                htmlFor="switch-ai-enabled"
                                                className="text-[13.5px] font-semibold text-ink"
                                            >
                                                Enable AI
                                            </Label>
                                            <p className="text-[12.5px] text-ink-secondary">
                                                Show AI Studio, SEO fill, readiness checks, and
                                                media tools in the Control Panel.
                                            </p>
                                        </div>
                                        <Switch
                                            id="switch-ai-enabled"
                                            data-testid="switch-ai-enabled"
                                            checked={enabled}
                                            onCheckedChange={setEnabled}
                                            aria-label="Enable AI"
                                        />
                                    </div>

                                    {/* Draft-only policy */}
                                    <div className="flex items-center justify-between gap-4 px-5 py-3.5">
                                        <div className="min-w-0 flex-1 space-y-0.5">
                                            <Label
                                                htmlFor="switch-ai-draft-only"
                                                className="text-[13.5px] font-semibold text-ink"
                                            >
                                                Draft-only policy
                                            </Label>
                                            <p className="text-[12.5px] text-ink-secondary">
                                                AI edits always land in draft or in review; humans
                                                publish.
                                            </p>
                                        </div>
                                        <Switch
                                            id="switch-ai-draft-only"
                                            data-testid="switch-ai-draft-only"
                                            checked={draftOnlyPolicy}
                                            onCheckedChange={setDraftOnlyPolicy}
                                            aria-label="Draft-only policy"
                                        />
                                    </div>

                                    {/* Default model tier */}
                                    <div className="flex items-center justify-between gap-4 px-5 py-3.5">
                                        <div className="min-w-0 flex-1 space-y-0.5">
                                            <Label
                                                htmlFor="select-ai-model-tier"
                                                className="text-[13.5px] font-semibold text-ink"
                                            >
                                                Default model tier
                                            </Label>
                                            <p className="text-[12.5px] text-ink-secondary">
                                                Balances latency, cost, and reasoning depth across
                                                configured providers.
                                            </p>
                                        </div>
                                        <div className="shrink-0 space-y-1">
                                            <NativeSelect
                                                id="select-ai-model-tier"
                                                data-testid="select-ai-model-tier"
                                                value={modelTier}
                                                onChange={(e) => setModelTier(e.target.value)}
                                                className="min-w-[148px] cursor-pointer"
                                            >
                                                <option value="cheapest">Cheapest</option>
                                                <option value="balanced">Balanced</option>
                                                <option value="smartest">Smartest</option>
                                            </NativeSelect>
                                            {fieldErrors.modelTier && (
                                                <p role="alert" className="text-xs text-danger">
                                                    {fieldErrors.modelTier}
                                                </p>
                                            )}
                                        </div>
                                    </div>

                                    {/* Daily token budget meter (`frame:11lvduaw8u`, `frame:ykplltfkyr`) */}
                                    <div
                                        data-testid="daily-token-budget-section"
                                        className="space-y-2 px-5 py-3.5"
                                    >
                                        <div className="flex flex-wrap items-baseline justify-between gap-2">
                                            <span className="text-[13.5px] font-semibold text-ink">
                                                Daily token budget
                                            </span>
                                            <span className="font-mono text-[12px] text-ink-secondary tabular-nums">
                                                {hasBudgetLimit
                                                    ? `${formatTokenCount(safeUsage)} / ${formatTokenCount(budgetLimit!)} tokens today`
                                                    : `${formatTokenCount(safeUsage)} tokens today · Unlimited`}
                                            </span>
                                        </div>
                                        {hasBudgetLimit ? (
                                            <div
                                                role="progressbar"
                                                aria-label="Daily token budget usage"
                                                aria-valuemin={0}
                                                aria-valuemax={budgetLimit!}
                                                aria-valuenow={Math.min(safeUsage, budgetLimit!)}
                                                aria-valuetext={`${formatTokenCount(safeUsage)} of ${formatTokenCount(budgetLimit!)} tokens (${budgetPercent}%)`}
                                                className="h-1.5 w-full overflow-hidden rounded-full bg-subtle"
                                            >
                                                <div
                                                    style={{ width: `${budgetPercent}%` }}
                                                    className={cn(
                                                        'h-full rounded-full transition-all',
                                                        budgetExceeded ? 'bg-danger' : 'bg-accent',
                                                    )}
                                                />
                                            </div>
                                        ) : (
                                            <div
                                                aria-hidden="true"
                                                className="h-1.5 w-full overflow-hidden rounded-full bg-subtle"
                                            />
                                        )}
                                        <p className="text-[11.5px] text-ink-muted">
                                            Configured in{' '}
                                            <code className="font-mono text-ink-secondary">
                                                ai.daily_token_budget
                                            </code>
                                            . Usage resets daily at UTC midnight.
                                        </p>
                                    </div>
                                </div>
                            </section>

                            {/* Section 2: Configured providers (Strictly read-only, zero keys) */}
                            <section
                                aria-label="Configured providers"
                                className="grid gap-4 border-t border-border pt-5 lg:grid-cols-[230px_minmax(0,1fr)]"
                            >
                                <div className="space-y-1">
                                    <h2 className="text-[14px] font-semibold text-ink">
                                        Configured providers
                                    </h2>
                                    <p className="text-[12.5px] leading-relaxed text-ink-muted">
                                        Provider credentials and failover chains are configured via
                                        environment variables and{' '}
                                        <code className="font-mono">config/stoke.yaml</code>. API
                                        keys are never displayed here.
                                    </p>
                                </div>

                                <div className="overflow-hidden rounded-xl border border-border bg-surface">
                                    <table
                                        data-testid="ai-providers-table"
                                        className="w-full border-collapse text-left text-[13px]"
                                    >
                                        <thead>
                                            <tr className="border-b border-border bg-subtle/40 text-[10.5px] font-semibold uppercase tracking-[0.06em] text-ink-muted">
                                                <th className="px-4 py-2.5">Capability</th>
                                                <th className="px-4 py-2.5">Provider</th>
                                                <th className="px-4 py-2.5 text-right">Status</th>
                                            </tr>
                                        </thead>
                                        <tbody className="divide-y divide-border-row">
                                            {aiSettings.providers.map((row) => (
                                                <tr
                                                    key={row.capability}
                                                    data-testid={`provider-row-${row.capability}`}
                                                >
                                                    <td className="px-4 py-2.5 font-medium text-ink whitespace-nowrap">
                                                        {row.label}
                                                    </td>
                                                    <td className="px-4 py-2.5 font-mono text-[12px] text-ink-secondary">
                                                        {row.providerChain}
                                                    </td>
                                                    <td className="px-4 py-2.5 text-right whitespace-nowrap">
                                                        {row.configured ? (
                                                            <span className="inline-flex items-center gap-1 rounded-sm border border-published/25 bg-published-soft px-2 py-0.5 text-[11.5px] font-medium text-published">
                                                                <Check
                                                                    className="h-3 w-3"
                                                                    strokeWidth={2.25}
                                                                    aria-hidden="true"
                                                                />
                                                                <span>Configured</span>
                                                            </span>
                                                        ) : (
                                                            <span className="inline-flex items-center gap-1 rounded-sm border border-border bg-subtle px-2 py-0.5 text-[11.5px] font-medium text-ink-muted">
                                                                <span aria-hidden="true">—</span>
                                                                <span>Not set</span>
                                                            </span>
                                                        )}
                                                    </td>
                                                </tr>
                                            ))}
                                        </tbody>
                                    </table>
                                </div>
                            </section>

                            {/* Section 3: Semantic & hybrid search (`frame:11lvduaw8u`, `frame:ykplltfkyr`) */}
                            <section
                                aria-label="Semantic and hybrid search"
                                className="grid gap-4 border-t border-border pt-5 lg:grid-cols-[230px_minmax(0,1fr)]"
                            >
                                <div className="space-y-1">
                                    <h2 className="text-[14px] font-semibold text-ink">
                                        Semantic &amp; hybrid search
                                    </h2>
                                    <p className="text-[12.5px] leading-relaxed text-ink-muted">
                                        Combines SQLite FTS5 keyword search with vector similarity
                                        for meaning-based lookup.
                                    </p>
                                </div>

                                <div className="divide-y divide-border overflow-hidden rounded-xl border border-border bg-surface">
                                    <div className="flex items-center justify-between gap-4 px-5 py-4">
                                        <div className="space-y-0.5">
                                            <div className="flex flex-wrap items-center gap-2">
                                                <Label
                                                    htmlFor="switch-ai-embeddings"
                                                    className="text-[13.5px] font-semibold text-ink"
                                                >
                                                    Vector embeddings
                                                </Label>
                                                <span
                                                    data-testid="semantic-backend-badge"
                                                    className="inline-flex items-center gap-1 rounded-sm border border-border bg-subtle px-2 py-0.5 font-mono text-[11px] text-ink-secondary"
                                                >
                                                    <Database
                                                        className="h-3 w-3 text-ink-muted"
                                                        strokeWidth={1.75}
                                                        aria-hidden="true"
                                                    />
                                                    <span>{backendLabel}</span>
                                                </span>
                                            </div>
                                            <p className="text-[12.5px] text-ink-secondary">
                                                Automatically embed published entries on save and
                                                blend semantic rank into search.
                                            </p>
                                        </div>
                                        <Switch
                                            id="switch-ai-embeddings"
                                            data-testid="switch-ai-embeddings"
                                            checked={embeddingsEnabled}
                                            onCheckedChange={setEmbeddingsEnabled}
                                            aria-label="Vector embeddings"
                                        />
                                    </div>

                                    <div className="flex flex-wrap items-center justify-between gap-3 px-5 py-3.5">
                                        <div className="space-y-0.5">
                                            <div
                                                data-testid="semantic-index-stats"
                                                className="text-[12.5px] text-ink-secondary tabular-nums"
                                            >
                                                <span className="font-mono font-medium text-ink">
                                                    {indexedEntries} / {totalEntries}
                                                </span>{' '}
                                                entries indexed
                                                {lastSyncedLabel ? (
                                                    <span className="text-ink-muted">
                                                        {' '}
                                                        · {lastSyncedLabel}
                                                    </span>
                                                ) : null}
                                            </div>
                                            {isDirty && (enabled || embeddingsEnabled) && (
                                                <p className="text-[11.5px] text-ink-muted">
                                                    Save changes before reindexing embeddings.
                                                </p>
                                            )}
                                        </div>

                                        <Button
                                            type="button"
                                            variant="outline"
                                            size="sm"
                                            disabled={!canReindexEmbeddings}
                                            data-testid="btn-reindex-embeddings"
                                            onClick={() => void handleReindexEmbeddings()}
                                            className="h-8 gap-1.5 text-[12.5px]"
                                        >
                                            {reindexing ? (
                                                <Loader2 className="h-3.5 w-3.5 animate-spin" />
                                            ) : (
                                                <RefreshCw
                                                    className="h-3.5 w-3.5"
                                                    strokeWidth={1.75}
                                                />
                                            )}
                                            <span>
                                                {reindexing
                                                    ? 'Reindexing…'
                                                    : 'Reindex embeddings'}
                                            </span>
                                        </Button>
                                    </div>
                                </div>
                            </section>
                        </div>
                    </div>
                </div>
            </StudioLayout>
        </>
    );
}
