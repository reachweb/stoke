/**
 * Control Panel Settings — Git & GitHub Remote Automation (`T9.6`, Paraframe `frame:9ul5skf7tl`).
 *
 * Strictly secret-free: never renders password inputs, private keys, or access tokens.
 * Displays read-only `.env` credential presence indicators, persists non-secret `git.*`
 * configuration atomically to `config/stoke.yaml` via Precognition-enabled `PUT /cp/settings/git`,
 * and runs on-demand non-destructive remote diagnostics via `POST /cp/git/test-connection`.
 */

import * as React from 'react';
import { Head, Link, router, usePage } from '@inertiajs/react';
import {
    AlertCircle,
    AlertTriangle,
    Check,
    CheckCircle2,
    ChevronDown,
    ChevronRight,
    GitBranch,
    Loader2,
    Minus,
} from 'lucide-react';
import { toast } from 'sonner';
import {
    SettingsDesktopNavRail,
    SettingsMobileNavBar,
} from '@/components/settings/SettingsNavRail';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Kbd } from '@/components/ui/kbd';
import { Label } from '@/components/ui/label';
import { NativeSelect } from '@/components/ui/NativeSelect';
import { Switch } from '@/components/ui/switch';
import { useSaveScope } from '@/hooks/useHotkeys';
import { StudioLayout } from '@/layouts/StudioLayout';
import { buildJsonHeaders, cpFetch } from '@/lib/csrf';
import { normalizeValidationErrors, precognitiveValidate } from '@/lib/precognition';
import { cn } from '@/lib/utils';
import type {
    GitPushConfigDto,
    RemoteConnectionTestResult,
    SettingsGitPayload,
} from '@/types/git';
import type { SharedPageProps } from '@/types/inertia';

type SettingsGitPageProps = SharedPageProps & SettingsGitPayload;

interface GitFormState {
    enabled: boolean;
    transport: string;
    repository: string;
    remote: string;
    branch: string;
    autoCommit: boolean;
    autoPush: boolean;
    trackMedia: boolean;
    commitTemplate: string;
    batchCommitTemplate: string;
    queueEnabled: boolean;
    dispatchDelaySeconds: string;
    inProcessFallback: boolean;
    pushMode: string;
    prBranch: string;
    prBranchPrefix: string;
    prDraft: boolean;
    conflictStrategy: string;
    commitCiSkip: boolean;
    authMethod: string;
    githubAppId: string;
    githubInstallationId: string;
    username: string;
    botName: string;
    botEmail: string;
}

function formFromDto(cfg: GitPushConfigDto): GitFormState {
    return {
        enabled: cfg.enabled,
        transport: cfg.transport || 'auto',
        repository: cfg.repository ?? '',
        remote: cfg.remote || 'origin',
        branch: cfg.branch || 'main',
        autoCommit: cfg.autoCommit,
        autoPush: cfg.autoPush,
        trackMedia: cfg.trackMedia,
        commitTemplate: cfg.commitTemplate || '',
        batchCommitTemplate: cfg.batchCommitTemplate || '',
        queueEnabled: cfg.queueEnabled,
        dispatchDelaySeconds: String(cfg.dispatchDelaySeconds ?? 60),
        inProcessFallback: cfg.inProcessFallback,
        pushMode: cfg.pushMode || 'direct',
        prBranch: cfg.prBranch || 'stoke/content',
        prBranchPrefix: cfg.prBranchPrefix || 'stoke/',
        prDraft: cfg.prDraft,
        conflictStrategy: cfg.conflictStrategy || 'rebase_then_pr',
        commitCiSkip: cfg.commitCiSkip,
        authMethod: cfg.authMethod || 'none',
        githubAppId: cfg.githubAppId ?? '',
        githubInstallationId: cfg.githubInstallationId ?? '',
        username: cfg.username || 'x-access-token',
        botName: cfg.botName ?? '',
        botEmail: cfg.botEmail ?? '',
    };
}

function parseDispatchDelaySeconds(raw: string): number {
    const trimmed = raw.trim();
    if (!/^-?\d+$/.test(trimmed)) {
        // Send `-1` so server-side validation returns the canonical `dispatchDelaySeconds` error
        // instead of silently overwriting a custom value with `60`.
        return -1;
    }
    const parsed = Number.parseInt(trimmed, 10);
    return Number.isSafeInteger(parsed) ? parsed : -1;
}

function buildUpdatePayload(form: GitFormState): Record<string, unknown> {
    return {
        enabled: form.enabled,
        transport: form.transport,
        repository: form.repository.trim() || null,
        remote: form.remote.trim(),
        branch: form.branch.trim(),
        autoCommit: form.autoCommit,
        autoPush: form.autoPush,
        trackMedia: form.trackMedia,
        commitTemplate: form.commitTemplate.trim(),
        batchCommitTemplate: form.batchCommitTemplate.trim(),
        queueEnabled: form.queueEnabled,
        dispatchDelaySeconds: parseDispatchDelaySeconds(form.dispatchDelaySeconds),
        inProcessFallback: form.inProcessFallback,
        pushMode: form.pushMode,
        prBranch: form.prBranch.trim(),
        prBranchPrefix: form.prBranchPrefix.trim(),
        prDraft: form.prDraft,
        conflictStrategy: form.conflictStrategy,
        commitCiSkip: form.commitCiSkip,
        authMethod: form.authMethod,
        githubAppId: form.githubAppId.trim() || null,
        githubInstallationId: form.githubInstallationId.trim() || null,
        username: form.username.trim(),
        botName: form.botName.trim() || null,
        botEmail: form.botEmail.trim() || null,
    };
}

function buildDiffUpdatePayload(
    form: GitFormState,
    baseline: GitFormState,
): Record<string, unknown> {
    const next = buildUpdatePayload(form);
    const prev = buildUpdatePayload(baseline);
    const diff: Record<string, unknown> = {};
    for (const [key, value] of Object.entries(next)) {
        if (value !== prev[key]) {
            diff[key] = value;
        }
    }
    return diff;
}

function formsEqual(a: GitFormState, b: GitFormState): boolean {
    return (
        a.enabled === b.enabled &&
        a.transport === b.transport &&
        a.repository === b.repository &&
        a.remote === b.remote &&
        a.branch === b.branch &&
        a.autoCommit === b.autoCommit &&
        a.autoPush === b.autoPush &&
        a.trackMedia === b.trackMedia &&
        a.commitTemplate === b.commitTemplate &&
        a.batchCommitTemplate === b.batchCommitTemplate &&
        a.queueEnabled === b.queueEnabled &&
        a.dispatchDelaySeconds === b.dispatchDelaySeconds &&
        a.inProcessFallback === b.inProcessFallback &&
        a.pushMode === b.pushMode &&
        a.prBranch === b.prBranch &&
        a.prBranchPrefix === b.prBranchPrefix &&
        a.prDraft === b.prDraft &&
        a.conflictStrategy === b.conflictStrategy &&
        a.commitCiSkip === b.commitCiSkip &&
        a.authMethod === b.authMethod &&
        a.githubAppId === b.githubAppId &&
        a.githubInstallationId === b.githubInstallationId &&
        a.username === b.username &&
        a.botName === b.botName &&
        a.botEmail === b.botEmail
    );
}

interface EnvSecretRow {
    envVar: string;
    usage: string;
    configured: boolean;
    testId: string;
}

export default function SettingsGitPage() {
    const props = usePage<SettingsGitPageProps>().props;
    const {
        gitSettings,
        remote,
        remotes,
        summary,
        lastSaved,
        configPath,
        saveUrl,
        testConnectionUrl,
        gitUrl,
        settingsUrl,
        aiSettingsUrl,
        tokensUrl,
    } = props;

    const cpPrefix = props.brand?.cpPrefix?.replace(/\/+$/, '') || '/cp';
    const gitSettingsUrl = `${cpPrefix}/settings/git`;

    const savedSnapshot = React.useMemo(() => formFromDto(gitSettings), [gitSettings]);
    const [form, setForm] = React.useState<GitFormState>(savedSnapshot);
    const [saving, setSaving] = React.useState(false);
    const [testingConnection, setTestingConnection] = React.useState(false);
    const [connectionResult, setConnectionResult] = React.useState<{
        ok: boolean;
        result?: RemoteConnectionTestResult;
        message: string;
    } | null>(null);
    const [fieldErrors, setFieldErrors] = React.useState<Record<string, string>>({});
    const [envOverrides, setEnvOverrides] = React.useState<string[]>([]);
    const [advancedOpen, setAdvancedOpen] = React.useState(false);
    const [enterpriseOpen, setEnterpriseOpen] = React.useState(() =>
        Boolean(gitSettings.githubApiBaseUrl || gitSettings.botName || gitSettings.botEmail),
    );
    const mountedRef = React.useRef(true);

    React.useEffect(() => {
        mountedRef.current = true;
        return () => {
            mountedRef.current = false;
        };
    }, []);

    React.useEffect(() => {
        setForm(savedSnapshot);
    }, [savedSnapshot]);

    const isDirty = React.useMemo(
        () => !formsEqual(form, savedSnapshot),
        [form, savedSnapshot],
    );

    const updateField = <K extends keyof GitFormState>(key: K, value: GitFormState[K]) => {
        setForm((prev) => ({ ...prev, [key]: value }));
        setFieldErrors((prev) => {
            if (!prev[key]) return prev;
            const next = { ...prev };
            delete next[key];
            return next;
        });
    };

    const handlePrecogBlur = React.useCallback(
        async (fieldName: string) => {
            try {
                const result = await precognitiveValidate({
                    url: saveUrl,
                    method: 'PUT',
                    payload: buildUpdatePayload(form),
                    validateOnly: [fieldName],
                    cpPrefix,
                });
                if (!mountedRef.current) return;
                setFieldErrors((prev) => {
                    const next = { ...prev };
                    if (result.errors[fieldName]) {
                        next[fieldName] = result.errors[fieldName];
                    } else {
                        delete next[fieldName];
                    }
                    return next;
                });
            } catch {
                // Ignore transient blur validation errors; full validation runs on save.
            }
        },
        [cpPrefix, form, saveUrl],
    );

    const handleDiscard = () => {
        setForm(savedSnapshot);
        setFieldErrors({});
        toast('Discarded unsaved Git settings changes.');
    };

    const handleSave = React.useCallback(async () => {
        if (saving || !isDirty) return;
        setSaving(true);
        setFieldErrors({});
        setEnvOverrides([]);

        try {
            const payload = buildDiffUpdatePayload(form, savedSnapshot);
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
                gitSettings?: GitPushConfigDto;
                envOverrides?: string[];
                errors?: Record<string, unknown>;
            };

            if (!resp.ok || !body.ok) {
                if (body.errors) {
                    setFieldErrors(normalizeValidationErrors(body.errors));
                }
                toast.error(body.message || `Failed to save Git settings (${resp.status}).`);
                return;
            }

            if (body.gitSettings) {
                setForm(formFromDto(body.gitSettings));
            }
            if (Array.isArray(body.envOverrides) && body.envOverrides.length > 0) {
                setEnvOverrides(body.envOverrides);
                toast.warning(body.message || 'Saved, but environment overrides remain active.');
            } else {
                toast.success(body.message || 'Git settings saved and reloaded.');
            }
            setConnectionResult(null);
            router.reload();
        } catch {
            if (mountedRef.current) {
                toast.error('Network error while saving Git settings.');
            }
        } finally {
            if (mountedRef.current) {
                setSaving(false);
            }
        }
    }, [cpPrefix, form, isDirty, saveUrl, savedSnapshot, saving]);

    useSaveScope({
        scopeId: 'settings-git',
        priority: 1,
        isDirty,
        isSaving: saving,
        enabled: true,
        onSave: () => {
            void handleSave();
        },
    });

    const isGithubApiResolved =
        summary.resolvedTransport === 'github_api' ||
        gitSettings.resolvedTransport === 'github_api';
    const isGithubApiSelected =
        form.transport === 'github_api' ||
        (form.transport === 'auto' && !summary.isRepo && form.repository.trim().length > 0);
    const canTestConnection =
        (summary.isRepo || isGithubApiResolved) && !isDirty && !testingConnection;

    const handleTestConnection = async () => {
        if (!canTestConnection) return;
        setTestingConnection(true);
        try {
            const resp = await cpFetch(
                testConnectionUrl,
                {
                    method: 'POST',
                    credentials: 'same-origin',
                    headers: buildJsonHeaders(),
                    body: JSON.stringify({}),
                },
                { cpPrefix },
            );
            if (!mountedRef.current) return;

            const body = (await resp.json().catch(() => ({}))) as {
                ok?: boolean;
                result?: RemoteConnectionTestResult;
                message?: string;
            };

            const ok = Boolean(resp.ok && body.ok);
            const message =
                body.message ||
                body.result?.message ||
                (ok ? 'Remote connection verified.' : `Connection test failed (HTTP ${resp.status}).`);
            setConnectionResult({ ok, result: body.result, message });
            if (ok) {
                toast.success(message);
            } else {
                toast.error(message);
            }
        } catch {
            if (mountedRef.current) {
                const msg = 'Network error while testing remote connection.';
                setConnectionResult({ ok: false, message: msg });
                toast.error(msg);
            }
        } finally {
            if (mountedRef.current) {
                setTestingConnection(false);
            }
        }
    };

    const envSecretRows: EnvSecretRow[] = [
        {
            envVar: 'STOKE_GIT_GITHUB_APP_PRIVATE_KEY',
            usage: 'RS256 JWT → 1h installation token',
            configured: gitSettings.secrets.githubAppPrivateKeyConfigured,
            testId: 'secret-row-github-app',
        },
        {
            envVar: 'STOKE_GIT_TOKEN',
            usage: 'Fine-grained PAT (fallback)',
            configured: gitSettings.secrets.tokenConfigured,
            testId: 'secret-row-pat',
        },
        {
            envVar: 'STOKE_GIT_SSH_PRIVATE_KEY',
            usage: 'Ed25519 deploy key (pinned GitHub hosts)',
            configured: gitSettings.secrets.sshPrivateKeyConfigured,
            testId: 'secret-row-ssh',
        },
    ];

    const INLINE_ERROR_KEYS = new Set([
        'transport',
        'repository',
        'remote',
        'branch',
        'dispatchDelaySeconds',
        'commitTemplate',
        'batchCommitTemplate',
        'pushMode',
        'conflictStrategy',
        'prBranch',
        'prBranchPrefix',
        'authMethod',
        'githubAppId',
        'githubInstallationId',
        'username',
        'botName',
        'botEmail',
    ]);
    const otherFieldErrors = Object.entries(fieldErrors).filter(
        ([key]) => !INLINE_ERROR_KEYS.has(key),
    );

    const renderFieldError = (key: string) => {
        const msg = fieldErrors[key];
        if (!msg) return null;
        return (
            <p role="alert" className="mt-1 flex items-center gap-1 text-[11.5px] text-danger">
                <AlertCircle className="h-3 w-3 shrink-0" aria-hidden="true" />
                <span>{msg}</span>
            </p>
        );
    };

    return (
        <>
            <Head title="Settings · Git" />

            <StudioLayout
                activeSection="settings"
                noMainScroll
                contentClassName="p-0"
                breadcrumbs={[
                    { label: 'Settings', href: settingsUrl },
                    { label: 'Git' },
                ]}
                topBarActions={
                    <div className="flex items-center gap-2.5">
                        <span className="hidden items-center rounded-sm border border-border bg-subtle px-2 py-0.5 font-mono text-[11px] text-ink-secondary sm:inline-flex">
                            {configPath || 'config/stoke.yaml'}
                        </span>
                        {isDirty ? (
                            <>
                                <span
                                    data-testid="settings-git-dirty-indicator"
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
                            data-testid="settings-git-topbar-save-btn"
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
                        activeKey="git"
                        settingsUrl={settingsUrl}
                        aiSettingsUrl={aiSettingsUrl}
                        tokensUrl={tokensUrl}
                        gitSettingsUrl={gitSettingsUrl}
                    />

                    {/* Main Settings Canvas */}
                    <div className="flex-1 min-w-0 overflow-y-auto bg-canvas">
                        <div className="mx-auto max-w-[920px] space-y-5 px-6 py-6">
                            <SettingsMobileNavBar
                                activeKey="git"
                                settingsUrl={settingsUrl}
                                aiSettingsUrl={aiSettingsUrl}
                                tokensUrl={tokensUrl}
                                gitSettingsUrl={gitSettingsUrl}
                            />

                            {/* Page Header (`frame:9ul5skf7tl`) */}
                            <header className="space-y-1.5">
                                <div className="text-[11px] font-medium uppercase tracking-[0.08em] text-ink-muted">
                                    Settings
                                </div>
                                <div className="flex flex-wrap items-center justify-between gap-3">
                                    <h1 className="text-[24px] font-semibold tracking-[-0.02em] text-ink leading-tight">
                                        Git &amp; GitHub remote
                                    </h1>
                                    <Button
                                        type="button"
                                        size="sm"
                                        disabled={saving || !isDirty}
                                        data-testid="settings-git-save-btn"
                                        onClick={() => void handleSave()}
                                        className="h-9 px-3.5 text-[13px]"
                                    >
                                        {saving ? 'Saving…' : 'Save changes'}
                                    </Button>
                                </div>
                                <p className="text-[13.5px] text-ink-secondary">
                                    Configure repository automation, queued batch pushes, and GitHub
                                    credentials. Non-secret settings write back to{' '}
                                    <code className="rounded-xs border border-border bg-subtle px-1.5 py-0.5 font-mono text-[12px] text-ink">
                                        {configPath || 'config/stoke.yaml'}
                                    </code>
                                    .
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

                            {envOverrides.length > 0 && (
                                <div
                                    role="status"
                                    data-testid="settings-git-env-overrides"
                                    className="flex items-start gap-2.5 rounded-lg border border-warning-border bg-warning-soft px-4 py-3 text-[12.5px] text-draft"
                                >
                                    <AlertTriangle
                                        className="mt-0.5 h-4 w-4 shrink-0"
                                        strokeWidth={1.75}
                                        aria-hidden="true"
                                    />
                                    <div className="space-y-1">
                                        <p className="font-medium text-ink">
                                            Environment overrides are active
                                        </p>
                                        <p className="text-ink-secondary">
                                            Saved to{' '}
                                            <code className="font-mono text-[12px]">
                                                config/stoke.yaml
                                            </code>
                                            , but these variables still take precedence at runtime:{' '}
                                            <code className="font-mono text-[12px] text-ink">
                                                {envOverrides.join(', ')}
                                            </code>
                                            .
                                        </p>
                                    </div>
                                </div>
                            )}

                            {otherFieldErrors.length > 0 && (
                                <div
                                    role="alert"
                                    data-testid="settings-git-errors-banner"
                                    className="flex items-start gap-2 rounded-lg border border-danger-border bg-danger-soft px-4 py-3 text-xs text-danger"
                                >
                                    <AlertCircle className="mt-0.5 h-3.5 w-3.5 shrink-0" aria-hidden="true" />
                                    <ul className="space-y-0.5">
                                        {otherFieldErrors.map(([field, msg]) => (
                                            <li key={field}>{msg}</li>
                                        ))}
                                    </ul>
                                </div>
                            )}

                            {/* Card 1: Automation & queue (`frame:9ul5skf7tl`) */}
                            <section
                                aria-label="Automation and queue"
                                className="grid gap-6 border-t border-border pt-6 lg:grid-cols-[210px_minmax(0,1fr)]"
                            >
                                <div className="space-y-1">
                                    <h2 className="text-[14px] font-semibold text-ink">
                                        Automation &amp; queue
                                    </h2>
                                    <p className="text-[12.5px] leading-relaxed text-ink-muted">
                                        What Stoke commits and pushes for you, and how long it waits.
                                    </p>
                                </div>

                                <div className="divide-y divide-border overflow-hidden rounded-xl border border-border bg-surface">
                                    <div className="flex items-center justify-between gap-4 px-5 py-3.5">
                                        <Label
                                            htmlFor="switch-git-enabled"
                                            className="text-[13.5px] font-semibold text-ink"
                                        >
                                            Enable Git integration
                                        </Label>
                                        <Switch
                                            id="switch-git-enabled"
                                            data-testid="switch-git-enabled"
                                            checked={form.enabled}
                                            onCheckedChange={(v) => updateField('enabled', v)}
                                            aria-label="Enable Git integration"
                                        />
                                    </div>

                                    <div className="flex items-center justify-between gap-4 px-5 py-3.5">
                                        <Label
                                            htmlFor="switch-git-auto-commit"
                                            className="text-[13.5px] font-semibold text-ink"
                                        >
                                            Auto-commit content changes
                                        </Label>
                                        <Switch
                                            id="switch-git-auto-commit"
                                            data-testid="switch-git-auto-commit"
                                            checked={form.autoCommit}
                                            onCheckedChange={(v) => updateField('autoCommit', v)}
                                            aria-label="Auto-commit content changes"
                                        />
                                    </div>

                                    <div className="flex items-center justify-between gap-4 px-5 py-3.5">
                                        <Label
                                            htmlFor="switch-git-auto-push"
                                            className="text-[13.5px] font-semibold text-ink"
                                        >
                                            Auto-push to remote
                                        </Label>
                                        <Switch
                                            id="switch-git-auto-push"
                                            data-testid="switch-git-auto-push"
                                            checked={form.autoPush}
                                            onCheckedChange={(v) => updateField('autoPush', v)}
                                            aria-label="Auto-push to remote"
                                        />
                                    </div>

                                    <div className="flex items-center justify-between gap-4 px-5 py-3.5">
                                        <div className="space-y-0.5">
                                            <Label
                                                htmlFor="switch-git-track-media"
                                                className="text-[13.5px] font-semibold text-ink"
                                            >
                                                Track local media &amp; sidecars
                                            </Label>
                                            <p className="text-[12px] text-ink-muted">
                                                Ignored for S3 disks
                                            </p>
                                        </div>
                                        <Switch
                                            id="switch-git-track-media"
                                            data-testid="switch-git-track-media"
                                            checked={form.trackMedia}
                                            onCheckedChange={(v) => updateField('trackMedia', v)}
                                            aria-label="Track local media and sidecars"
                                        />
                                    </div>

                                    <div className="grid gap-4 px-5 py-4 sm:grid-cols-2">
                                        <div>
                                            <Label
                                                htmlFor="select-git-transport"
                                                className="mb-1.5 block text-[12.5px] font-medium text-ink-secondary"
                                            >
                                                Transport
                                            </Label>
                                            <NativeSelect
                                                id="select-git-transport"
                                                data-testid="select-git-transport"
                                                value={form.transport}
                                                onChange={(e) => {
                                                    const nextTransport = e.target.value;
                                                    updateField('transport', nextTransport);
                                                    const nextUsesApi =
                                                        nextTransport === 'github_api' ||
                                                        (nextTransport === 'auto' &&
                                                            !summary.isRepo &&
                                                            form.repository.trim().length > 0);
                                                    if (
                                                        nextUsesApi &&
                                                        form.authMethod === 'ssh_deploy_key'
                                                    ) {
                                                        updateField('authMethod', 'github_app');
                                                    }
                                                }}
                                                className="w-full cursor-pointer"
                                            >
                                                <option value="auto">
                                                    Auto (local Git or GitHub API)
                                                </option>
                                                <option value="local_cli">Local Git CLI</option>
                                                <option value="github_api">
                                                    GitHub API (Cloud / Serverless)
                                                </option>
                                            </NativeSelect>
                                            <p className="mt-1.5 text-[11.5px] leading-snug text-ink-muted">
                                                Use GitHub API on ephemeral platforms like Laravel
                                                Cloud where no local{' '}
                                                <code className="font-mono">.git</code> folder
                                                exists.
                                            </p>
                                            {renderFieldError('transport')}
                                        </div>

                                        {form.transport !== 'local_cli' && (
                                            <div>
                                                <Label
                                                    htmlFor="input-git-repository"
                                                    className="mb-1.5 block text-[12.5px] font-medium text-ink-secondary"
                                                >
                                                    GitHub repository (owner/repo)
                                                </Label>
                                                <Input
                                                    id="input-git-repository"
                                                    data-testid="input-git-repository"
                                                    value={form.repository}
                                                    onChange={(e) =>
                                                        updateField('repository', e.target.value)
                                                    }
                                                    onBlur={() =>
                                                        void handlePrecogBlur('repository')
                                                    }
                                                    aria-invalid={Boolean(fieldErrors.repository)}
                                                    className="h-9 font-mono text-[13px]"
                                                    placeholder="owner/repo"
                                                />
                                                <p className="mt-1.5 text-[11.5px] leading-snug text-ink-muted">
                                                    Required for GitHub API commits without a local
                                                    Git remote.
                                                </p>
                                                {renderFieldError('repository')}
                                            </div>
                                        )}
                                    </div>

                                    <div className="grid gap-4 px-5 py-4 sm:grid-cols-[1fr_1fr_1.45fr]">
                                        <div>
                                            <Label
                                                htmlFor="input-git-remote"
                                                className="mb-1.5 block text-[12.5px] font-medium text-ink-secondary"
                                            >
                                                Remote
                                            </Label>
                                            <Input
                                                id="input-git-remote"
                                                data-testid="input-git-remote"
                                                list="git-detected-remotes"
                                                value={form.remote}
                                                onChange={(e) => updateField('remote', e.target.value)}
                                                onBlur={() => void handlePrecogBlur('remote')}
                                                aria-invalid={Boolean(fieldErrors.remote)}
                                                className="h-9 font-mono text-[13px]"
                                                placeholder="origin"
                                            />
                                            {remotes.length > 0 && (
                                                <datalist id="git-detected-remotes">
                                                    {remotes.map((r) => (
                                                        <option key={r.name} value={r.name} />
                                                    ))}
                                                </datalist>
                                            )}
                                            {renderFieldError('remote')}
                                        </div>

                                        <div>
                                            <Label
                                                htmlFor="input-git-branch"
                                                className="mb-1.5 block text-[12.5px] font-medium text-ink-secondary"
                                            >
                                                Target branch
                                            </Label>
                                            <Input
                                                id="input-git-branch"
                                                data-testid="input-git-branch"
                                                value={form.branch}
                                                onChange={(e) => updateField('branch', e.target.value)}
                                                onBlur={() => void handlePrecogBlur('branch')}
                                                aria-invalid={Boolean(fieldErrors.branch)}
                                                className="h-9 font-mono text-[13px]"
                                                placeholder="main"
                                            />
                                            {renderFieldError('branch')}
                                        </div>

                                        <div>
                                            <Label
                                                htmlFor="input-git-debounce"
                                                className="mb-1.5 block text-[12.5px] font-medium text-ink-secondary"
                                            >
                                                Queue debounce
                                            </Label>
                                            <div className="relative">
                                                <Input
                                                    id="input-git-debounce"
                                                    data-testid="input-git-debounce"
                                                    type="number"
                                                    min={0}
                                                    max={3600}
                                                    value={form.dispatchDelaySeconds}
                                                    onChange={(e) =>
                                                        updateField(
                                                            'dispatchDelaySeconds',
                                                            e.target.value,
                                                        )
                                                    }
                                                    onBlur={() =>
                                                        void handlePrecogBlur(
                                                            'dispatchDelaySeconds',
                                                        )
                                                    }
                                                    aria-invalid={Boolean(
                                                        fieldErrors.dispatchDelaySeconds,
                                                    )}
                                                    className="h-9 pr-20 font-mono text-[13px] tabular-nums"
                                                />
                                                <span className="pointer-events-none absolute inset-y-0 right-3 flex items-center text-[12px] text-ink-muted">
                                                    seconds
                                                </span>
                                            </div>
                                            <p className="mt-1.5 text-[11.5px] leading-snug text-ink-muted">
                                                Coalesces rapid edits into one commit with{' '}
                                                <span className="whitespace-nowrap font-mono text-ink-secondary">
                                                    Co-authored-by
                                                </span>{' '}
                                                trailers on the git queue
                                            </p>
                                            {renderFieldError('dispatchDelaySeconds')}
                                        </div>
                                    </div>

                                    {/* Collapsible advanced queue & commit templates */}
                                    <div className="px-5 py-3">
                                        <button
                                            type="button"
                                            onClick={() => setAdvancedOpen((v) => !v)}
                                            aria-expanded={advancedOpen}
                                            data-testid="toggle-git-advanced"
                                            className="inline-flex items-center gap-1.5 text-[12.5px] font-medium text-ink-secondary hover:text-ink cursor-pointer"
                                        >
                                            {advancedOpen ? (
                                                <ChevronDown className="h-3.5 w-3.5" />
                                            ) : (
                                                <ChevronRight className="h-3.5 w-3.5" />
                                            )}
                                            <span>Queue worker &amp; commit templates</span>
                                        </button>

                                        {advancedOpen && (
                                            <div className="mt-4 space-y-4 border-t border-border-row pt-4">
                                                <div className="flex items-center justify-between gap-4">
                                                    <div className="space-y-0.5">
                                                        <Label
                                                            htmlFor="switch-git-queue-enabled"
                                                            className="text-[13px] font-medium text-ink"
                                                        >
                                                            Batch mutations on background queue
                                                        </Label>
                                                        <p className="text-[11.5px] text-ink-muted">
                                                            When off, auto-commits run inline per
                                                            save instead of debouncing on the{' '}
                                                            <code className="font-mono">git</code>{' '}
                                                            queue.
                                                        </p>
                                                    </div>
                                                    <Switch
                                                        id="switch-git-queue-enabled"
                                                        data-testid="switch-git-queue-enabled"
                                                        checked={form.queueEnabled}
                                                        onCheckedChange={(v) =>
                                                            updateField('queueEnabled', v)
                                                        }
                                                    />
                                                </div>

                                                <div className="flex items-center justify-between gap-4">
                                                    <div className="space-y-0.5">
                                                        <Label
                                                            htmlFor="switch-git-in-process"
                                                            className="text-[13px] font-medium text-ink"
                                                        >
                                                            In-process git worker fallback
                                                        </Label>
                                                        <p className="text-[11.5px] text-ink-muted">
                                                            Legacy single-process fallback for{' '}
                                                            <code className="font-mono">
                                                                QUEUE_CONNECTION=sync
                                                            </code>
                                                            . Prefer{' '}
                                                            <code className="font-mono">
                                                                stoke serve --worker
                                                            </code>{' '}
                                                            for single-container deployments so all
                                                            queues drain cleanly.
                                                        </p>
                                                    </div>
                                                    <Switch
                                                        id="switch-git-in-process"
                                                        data-testid="switch-git-in-process"
                                                        checked={form.inProcessFallback}
                                                        onCheckedChange={(v) =>
                                                            updateField('inProcessFallback', v)
                                                        }
                                                    />
                                                </div>

                                                <div className="grid gap-4 sm:grid-cols-2">
                                                    <div>
                                                        <Label
                                                            htmlFor="input-git-commit-template"
                                                            className="mb-1.5 block text-[12.5px] font-medium text-ink-secondary"
                                                        >
                                                            Single-edit commit template
                                                        </Label>
                                                        <Input
                                                            id="input-git-commit-template"
                                                            value={form.commitTemplate}
                                                            onChange={(e) =>
                                                                updateField(
                                                                    'commitTemplate',
                                                                    e.target.value,
                                                                )
                                                            }
                                                            className="h-9 font-mono text-[12px]"
                                                        />
                                                        {renderFieldError('commitTemplate')}
                                                    </div>
                                                    <div>
                                                        <Label
                                                            htmlFor="input-git-batch-template"
                                                            className="mb-1.5 block text-[12.5px] font-medium text-ink-secondary"
                                                        >
                                                            Batched commit template
                                                        </Label>
                                                        <Input
                                                            id="input-git-batch-template"
                                                            value={form.batchCommitTemplate}
                                                            onChange={(e) =>
                                                                updateField(
                                                                    'batchCommitTemplate',
                                                                    e.target.value,
                                                                )
                                                            }
                                                            className="h-9 font-mono text-[12px]"
                                                        />
                                                        {renderFieldError('batchCommitTemplate')}
                                                    </div>
                                                </div>
                                            </div>
                                        )}
                                    </div>
                                </div>
                            </section>

                            {/* Card 2: Publishing & conflict policy (`frame:9ul5skf7tl`) */}
                            <section
                                aria-label="Publishing and conflict policy"
                                className="grid gap-6 border-t border-border pt-6 lg:grid-cols-[210px_minmax(0,1fr)]"
                            >
                                <div className="space-y-1">
                                    <h2 className="text-[14px] font-semibold text-ink">
                                        Publishing &amp; conflict policy
                                    </h2>
                                    <p className="text-[12.5px] leading-relaxed text-ink-muted">
                                        Where pushes land, and what happens when the remote has
                                        moved on.
                                    </p>
                                </div>

                                <div className="divide-y divide-border overflow-hidden rounded-xl border border-border bg-surface">
                                    <div className="grid gap-4 px-5 py-4 sm:grid-cols-2">
                                        <div>
                                            <Label
                                                htmlFor="select-git-push-mode"
                                                className="mb-1.5 block text-[12.5px] font-medium text-ink-secondary"
                                            >
                                                Push mode
                                            </Label>
                                            <NativeSelect
                                                id="select-git-push-mode"
                                                data-testid="select-git-push-mode"
                                                value={form.pushMode}
                                                onChange={(e) =>
                                                    updateField('pushMode', e.target.value)
                                                }
                                                className="w-full cursor-pointer"
                                            >
                                                <option value="direct">
                                                    Direct to target branch
                                                </option>
                                                <option value="pull_request">
                                                    Pull request branch
                                                </option>
                                            </NativeSelect>
                                            {renderFieldError('pushMode')}
                                        </div>

                                        <div>
                                            <Label
                                                htmlFor="select-git-conflict-strategy"
                                                className="mb-1.5 block text-[12.5px] font-medium text-ink-secondary"
                                            >
                                                Conflict strategy
                                            </Label>
                                            <NativeSelect
                                                id="select-git-conflict-strategy"
                                                data-testid="select-git-conflict-strategy"
                                                value={form.conflictStrategy}
                                                onChange={(e) =>
                                                    updateField('conflictStrategy', e.target.value)
                                                }
                                                className="w-full cursor-pointer"
                                            >
                                                <option value="rebase_then_pr">
                                                    Rebase cleanly, open PR on conflict
                                                </option>
                                                <option value="rebase_or_fail">
                                                    Rebase cleanly, fail on conflict
                                                </option>
                                                <option value="fail_fast">
                                                    Fail fast without rebase
                                                </option>
                                            </NativeSelect>
                                            {renderFieldError('conflictStrategy')}
                                        </div>

                                        <div>
                                            <Label
                                                htmlFor="input-git-pr-branch"
                                                className="mb-1.5 block text-[12.5px] font-medium text-ink-secondary"
                                            >
                                                PR branch
                                            </Label>
                                            <Input
                                                id="input-git-pr-branch"
                                                data-testid="input-git-pr-branch"
                                                value={form.prBranch}
                                                onChange={(e) =>
                                                    updateField('prBranch', e.target.value)
                                                }
                                                onBlur={() => void handlePrecogBlur('prBranch')}
                                                aria-invalid={Boolean(fieldErrors.prBranch)}
                                                className="h-9 font-mono text-[13px]"
                                                placeholder="stoke/content"
                                            />
                                            {renderFieldError('prBranch')}
                                        </div>

                                        <div className="flex items-end pb-1">
                                            <div className="flex w-full items-center justify-between gap-3">
                                                <Label
                                                    htmlFor="switch-git-pr-draft"
                                                    className="text-[13px] font-medium text-ink"
                                                >
                                                    Open PRs as draft
                                                </Label>
                                                <Switch
                                                    id="switch-git-pr-draft"
                                                    data-testid="switch-git-pr-draft"
                                                    checked={form.prDraft}
                                                    onCheckedChange={(v) =>
                                                        updateField('prDraft', v)
                                                    }
                                                    aria-label="Open PRs as draft"
                                                />
                                            </div>
                                        </div>

                                        <div className="sm:col-span-2">
                                            <Label
                                                htmlFor="input-git-pr-branch-prefix"
                                                className="mb-1.5 block text-[12.5px] font-medium text-ink-secondary"
                                            >
                                                Conflict recovery branch prefix
                                            </Label>
                                            <Input
                                                id="input-git-pr-branch-prefix"
                                                data-testid="input-git-pr-branch-prefix"
                                                value={form.prBranchPrefix}
                                                onChange={(e) =>
                                                    updateField('prBranchPrefix', e.target.value)
                                                }
                                                onBlur={() =>
                                                    void handlePrecogBlur('prBranchPrefix')
                                                }
                                                aria-invalid={Boolean(fieldErrors.prBranchPrefix)}
                                                className="h-9 max-w-[260px] font-mono text-[13px]"
                                                placeholder="stoke/"
                                            />
                                            {renderFieldError('prBranchPrefix')}
                                        </div>
                                    </div>

                                    <div className="flex items-center justify-between gap-4 px-5 py-3.5">
                                        <div className="space-y-0.5">
                                            <Label
                                                htmlFor="switch-git-skip-ci"
                                                className="text-[13.5px] font-semibold text-ink"
                                            >
                                                Append [skip ci] to auto-commits
                                            </Label>
                                            <p className="text-[12px] text-ink-muted">
                                                Leave off if GitHub requires status checks before
                                                merging PRs.
                                            </p>
                                        </div>
                                        <Switch
                                            id="switch-git-skip-ci"
                                            data-testid="switch-git-skip-ci"
                                            checked={form.commitCiSkip}
                                            onCheckedChange={(v) => updateField('commitCiSkip', v)}
                                            aria-label="Append [skip ci] to auto-commits"
                                        />
                                    </div>
                                </div>
                            </section>

                            {/* Card 3: GitHub authentication (`frame:9ul5skf7tl`) */}
                            <section
                                aria-label="GitHub authentication"
                                className="grid gap-6 border-t border-border pt-6 lg:grid-cols-[210px_minmax(0,1fr)]"
                            >
                                <div className="space-y-1">
                                    <h2 className="text-[14px] font-semibold text-ink">
                                        GitHub authentication
                                    </h2>
                                    <p className="text-[12.5px] leading-relaxed text-ink-muted">
                                        Secrets are read-only here. Set them in{' '}
                                        <code className="rounded-xs border border-border bg-subtle px-1 py-0.5 font-mono text-[11px] text-ink-secondary">
                                            .env
                                        </code>
                                        .
                                    </p>
                                </div>

                                <div className="divide-y divide-border overflow-hidden rounded-xl border border-border bg-surface">
                                    <div className="space-y-4 px-5 py-4">
                                        <div className="grid gap-4 sm:grid-cols-3">
                                            <div
                                                className={cn(
                                                    form.authMethod === 'none' && 'sm:col-span-3',
                                                )}
                                            >
                                                <Label
                                                    htmlFor="select-git-auth-method"
                                                    className="mb-1.5 block text-[12.5px] font-medium text-ink-secondary"
                                                >
                                                    Auth method
                                                </Label>
                                                <NativeSelect
                                                    id="select-git-auth-method"
                                                    data-testid="select-git-auth-method"
                                                    value={form.authMethod}
                                                    onChange={(e) =>
                                                        updateField('authMethod', e.target.value)
                                                    }
                                                    className="w-full cursor-pointer"
                                                >
                                                    <option value="github_app">
                                                        GitHub App (recommended)
                                                    </option>
                                                    <option value="pat">
                                                        Personal access token (PAT)
                                                    </option>
                                                    <option
                                                        value="ssh_deploy_key"
                                                        disabled={isGithubApiSelected}
                                                    >
                                                        SSH deploy key
                                                        {isGithubApiSelected
                                                            ? ' (Local Git CLI only)'
                                                            : ''}
                                                    </option>
                                                    <option value="none">None (local only)</option>
                                                </NativeSelect>
                                                {isGithubApiSelected && (
                                                    <p className="mt-1.5 text-[11.5px] text-ink-muted">
                                                        SSH deploy keys require Local Git CLI; use
                                                        GitHub App or PAT with GitHub API transport.
                                                    </p>
                                                )}
                                                {renderFieldError('authMethod')}
                                            </div>

                                            {form.authMethod === 'github_app' && (
                                                <>
                                                    <div>
                                                        <Label
                                                            htmlFor="input-git-app-id"
                                                            className="mb-1.5 block text-[12.5px] font-medium text-ink-secondary"
                                                        >
                                                            App ID
                                                        </Label>
                                                        <Input
                                                            id="input-git-app-id"
                                                            data-testid="input-git-app-id"
                                                            value={form.githubAppId}
                                                            onChange={(e) =>
                                                                updateField(
                                                                    'githubAppId',
                                                                    e.target.value,
                                                                )
                                                            }
                                                            className="h-9 font-mono text-[13px] tabular-nums"
                                                            placeholder="948210"
                                                        />
                                                        {renderFieldError('githubAppId')}
                                                    </div>

                                                    <div>
                                                        <Label
                                                            htmlFor="input-git-installation-id"
                                                            className="mb-1.5 block text-[12.5px] font-medium text-ink-secondary"
                                                        >
                                                            Installation ID
                                                        </Label>
                                                        <Input
                                                            id="input-git-installation-id"
                                                            data-testid="input-git-installation-id"
                                                            value={form.githubInstallationId}
                                                            onChange={(e) =>
                                                                updateField(
                                                                    'githubInstallationId',
                                                                    e.target.value,
                                                                )
                                                            }
                                                            className="h-9 font-mono text-[13px] tabular-nums"
                                                            placeholder="51829403"
                                                        />
                                                        {renderFieldError('githubInstallationId')}
                                                    </div>
                                                </>
                                            )}

                                            {form.authMethod === 'pat' && (
                                                <div className="sm:col-span-2">
                                                    <Label
                                                        htmlFor="input-git-username"
                                                        className="mb-1.5 block text-[12.5px] font-medium text-ink-secondary"
                                                    >
                                                        HTTPS username
                                                    </Label>
                                                    <Input
                                                        id="input-git-username"
                                                        data-testid="input-git-username"
                                                        value={form.username}
                                                        onChange={(e) =>
                                                            updateField('username', e.target.value)
                                                        }
                                                        className="h-9 font-mono text-[13px]"
                                                        placeholder="x-access-token"
                                                    />
                                                    {renderFieldError('username')}
                                                </div>
                                            )}

                                            {form.authMethod === 'ssh_deploy_key' && (
                                                <div className="sm:col-span-2">
                                                    <div className="mb-1.5 text-[12.5px] font-medium text-ink-secondary">
                                                        SSH host verification (read-only)
                                                    </div>
                                                    <div
                                                        data-testid="ssh-known-hosts-readonly"
                                                        className="flex h-9 items-center rounded-sm border border-border bg-subtle px-3 font-mono text-[12px] text-ink-secondary"
                                                    >
                                                        {gitSettings.sshKnownHostsPath
                                                            ? gitSettings.sshKnownHostsPath
                                                            : 'Pinned GitHub host keys (built-in)'}
                                                    </div>
                                                </div>
                                            )}
                                        </div>

                                        {/* Collapsible GHES & custom bot identity */}
                                        <div>
                                            <button
                                                type="button"
                                                onClick={() => setEnterpriseOpen((v) => !v)}
                                                aria-expanded={enterpriseOpen}
                                                data-testid="toggle-git-enterprise"
                                                className="inline-flex items-center gap-1.5 text-[12px] font-medium text-ink-secondary hover:text-ink cursor-pointer"
                                            >
                                                {enterpriseOpen ? (
                                                    <ChevronDown className="h-3.5 w-3.5" />
                                                ) : (
                                                    <ChevronRight className="h-3.5 w-3.5" />
                                                )}
                                                <span>
                                                    GitHub Enterprise API &amp; bot committer
                                                    identity
                                                </span>
                                            </button>

                                            {enterpriseOpen && (
                                                <div className="mt-3 grid gap-3 border-t border-border-row pt-3 sm:grid-cols-3">
                                                    <div className="sm:col-span-3 rounded-[6px] border border-border-row bg-surface-raised/60 px-3 py-2.5 text-[12px] text-ink-secondary">
                                                        <div className="font-medium text-ink">
                                                            GitHub API base URL (read-only)
                                                        </div>
                                                        <div className="mt-0.5 font-mono text-[11.5px] text-ink">
                                                            {gitSettings.githubApiBaseUrl ||
                                                                'https://api.github.com (default)'}
                                                        </div>
                                                        <p className="mt-1 text-[11.5px] text-ink-tertiary">
                                                            For GitHub Enterprise Server, configure{' '}
                                                            <code className="font-mono text-[11px] text-ink-secondary">
                                                                git.auth.github_api_base_url
                                                            </code>{' '}
                                                            in{' '}
                                                            <code className="font-mono text-[11px] text-ink-secondary">
                                                                config/stoke.yaml
                                                            </code>{' '}
                                                            or{' '}
                                                            <code className="font-mono text-[11px] text-ink-secondary">
                                                                STOKE_GIT_GITHUB_API_BASE_URL
                                                            </code>{' '}
                                                            in{' '}
                                                            <code className="font-mono text-[11px] text-ink-secondary">
                                                                .env
                                                            </code>
                                                            . Read-only in the Control Panel so{' '}
                                                            <code className="font-mono text-[11px] text-ink-secondary">
                                                                .env
                                                            </code>{' '}
                                                            tokens cannot be redirected over HTTP.
                                                        </p>
                                                    </div>

                                                    <div>
                                                        <Label
                                                            htmlFor="input-git-bot-name"
                                                            className="mb-1 block text-[12px] font-medium text-ink-secondary"
                                                        >
                                                            Bot committer name
                                                        </Label>
                                                        <Input
                                                            id="input-git-bot-name"
                                                            value={form.botName}
                                                            onChange={(e) =>
                                                                updateField(
                                                                    'botName',
                                                                    e.target.value,
                                                                )
                                                            }
                                                            className="h-9 text-[13px]"
                                                            placeholder="Stoke CMS"
                                                        />
                                                        {renderFieldError('botName')}
                                                    </div>

                                                    <div className="sm:col-span-2">
                                                        <Label
                                                            htmlFor="input-git-bot-email"
                                                            className="mb-1 block text-[12px] font-medium text-ink-secondary"
                                                        >
                                                            Bot committer email
                                                        </Label>
                                                        <Input
                                                            id="input-git-bot-email"
                                                            value={form.botEmail}
                                                            onChange={(e) =>
                                                                updateField(
                                                                    'botEmail',
                                                                    e.target.value,
                                                                )
                                                            }
                                                            onBlur={() =>
                                                                void handlePrecogBlur('botEmail')
                                                            }
                                                            aria-invalid={Boolean(
                                                                fieldErrors.botEmail,
                                                            )}
                                                            className="h-9 font-mono text-[12.5px]"
                                                            placeholder="stoke-cms[bot]@users.noreply.github.com"
                                                        />
                                                        {renderFieldError('botEmail')}
                                                    </div>
                                                </div>
                                            )}
                                        </div>
                                    </div>

                                    {/* Read-only .env credential presence table (`frame:9ul5skf7tl`) */}
                                    <div className="overflow-x-auto">
                                        <table
                                            data-testid="git-env-secrets-table"
                                            className="w-full border-collapse text-left text-[12.5px]"
                                        >
                                            <thead>
                                                <tr className="border-b border-border bg-subtle text-[10.5px] font-semibold uppercase tracking-[0.06em] text-ink-muted">
                                                    <th className="px-4 py-2">
                                                        Environment variable
                                                    </th>
                                                    <th className="px-4 py-2">Usage</th>
                                                    <th className="px-4 py-2 text-right">Status</th>
                                                </tr>
                                            </thead>
                                            <tbody className="divide-y divide-border-row">
                                                {envSecretRows.map((row) => (
                                                    <tr key={row.envVar} data-testid={row.testId}>
                                                        <td className="px-4 py-2.5 font-mono text-[11.5px] text-ink whitespace-nowrap">
                                                            {row.envVar}
                                                        </td>
                                                        <td className="px-4 py-2.5 text-[12px] text-ink-secondary">
                                                            {row.usage}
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
                                                                    <Minus
                                                                        className="h-3 w-3"
                                                                        strokeWidth={2}
                                                                        aria-hidden="true"
                                                                    />
                                                                    <span>Not set</span>
                                                                </span>
                                                            )}
                                                        </td>
                                                    </tr>
                                                ))}
                                            </tbody>
                                        </table>
                                    </div>

                                    {/* Connection diagnostic footer (`frame:9ul5skf7tl`) */}
                                    <div
                                        data-testid="git-connection-status"
                                        className="flex flex-wrap items-center justify-between gap-3 px-5 py-3.5"
                                    >
                                        <div className="flex min-w-0 flex-1 items-start gap-2.5">
                                            {connectionResult ? (
                                                connectionResult.ok ? (
                                                    <CheckCircle2
                                                        className="mt-0.5 h-4 w-4 shrink-0 text-published"
                                                        strokeWidth={1.75}
                                                        aria-hidden="true"
                                                    />
                                                ) : (
                                                    <AlertCircle
                                                        className="mt-0.5 h-4 w-4 shrink-0 text-danger"
                                                        strokeWidth={1.75}
                                                        aria-hidden="true"
                                                    />
                                                )
                                            ) : (
                                                <GitBranch
                                                    className="mt-0.5 h-4 w-4 shrink-0 text-ink-muted"
                                                    strokeWidth={1.75}
                                                    aria-hidden="true"
                                                />
                                            )}

                                            <div className="min-w-0 text-[13px] leading-snug">
                                                {connectionResult ? (
                                                    <>
                                                        <div className="font-medium text-ink">
                                                            {connectionResult.ok &&
                                                            connectionResult.result?.github ? (
                                                                <>
                                                                    Connected to{' '}
                                                                    <span className="font-mono text-[12.5px]">
                                                                        {
                                                                            connectionResult.result
                                                                                .github.fullName
                                                                        }
                                                                    </span>
                                                                </>
                                                            ) : connectionResult.ok ? (
                                                                <>
                                                                    Connected to{' '}
                                                                    <span className="font-mono text-[12.5px]">
                                                                        {connectionResult.result
                                                                            ?.remote ||
                                                                            gitSettings.remote}
                                                                    </span>
                                                                </>
                                                            ) : (
                                                                'Connection check failed'
                                                            )}
                                                        </div>
                                                        <p
                                                            className={cn(
                                                                'mt-0.5 text-[12px]',
                                                                connectionResult.ok
                                                                    ? 'text-ink-muted'
                                                                    : 'text-danger',
                                                            )}
                                                        >
                                                            {connectionResult.message}
                                                        </p>
                                                    </>
                                                ) : isGithubApiResolved ? (
                                                    <>
                                                        <div className="text-ink">
                                                            GitHub API →{' '}
                                                            <span className="font-mono text-[12.5px] font-medium">
                                                                {gitSettings.repository ||
                                                                    summary.repository ||
                                                                    'repository not set'}
                                                            </span>
                                                        </div>
                                                        <p className="mt-0.5 text-[12px] text-ink-muted">
                                                            {isDirty
                                                                ? 'Save changes before testing the GitHub API connection.'
                                                                : gitSettings.authReady
                                                                  ? 'Credentials found in .env — run a test to verify GitHub API push access.'
                                                                  : 'Set repository and GitHub App or PAT credentials in .env to enable API commits.'}
                                                        </p>
                                                    </>
                                                ) : !summary.isRepo ? (
                                                    <>
                                                        <div className="font-medium text-ink">
                                                            Workspace is not a Git repository
                                                        </div>
                                                        <p className="mt-0.5 text-[12px] text-ink-muted">
                                                            Initialize Git and add a remote before
                                                            testing remote pushes.
                                                        </p>
                                                    </>
                                                ) : remote ? (
                                                    <>
                                                        <div className="text-ink">
                                                            Remote{' '}
                                                            <code className="font-mono text-[12.5px] font-medium">
                                                                {remote.name}
                                                            </code>{' '}
                                                            →{' '}
                                                            <span className="font-mono text-[12.5px] font-medium">
                                                                {remote.githubRepo
                                                                    ? `${remote.githubRepo.owner}/${remote.githubRepo.repo}`
                                                                    : remote.url}
                                                            </span>
                                                        </div>
                                                        <p className="mt-0.5 text-[12px] text-ink-muted">
                                                            {isDirty
                                                                ? 'Save changes before testing the remote connection.'
                                                                : gitSettings.authReady
                                                                  ? 'Credentials found in .env — run a test to verify push access.'
                                                                  : 'Add the required credential in .env to enable pushing.'}
                                                        </p>
                                                    </>
                                                ) : (
                                                    <>
                                                        <div className="font-medium text-ink">
                                                            No remote named{' '}
                                                            <code className="font-mono text-[12.5px]">
                                                                {gitSettings.remote}
                                                            </code>{' '}
                                                            detected
                                                        </div>
                                                        <p className="mt-0.5 text-[12px] text-ink-muted">
                                                            Add a Git remote in the repository or{' '}
                                                            <Link
                                                                href={gitUrl}
                                                                className="text-ink underline decoration-signal-strong underline-offset-2"
                                                            >
                                                                view Git status
                                                            </Link>
                                                            .
                                                        </p>
                                                    </>
                                                )}
                                            </div>
                                        </div>

                                        <Button
                                            type="button"
                                            variant="outline"
                                            size="sm"
                                            disabled={!canTestConnection}
                                            data-testid="btn-test-git-connection"
                                            onClick={() => void handleTestConnection()}
                                            className="h-9 shrink-0 gap-1.5 px-3.5 text-[13px]"
                                        >
                                            {testingConnection && (
                                                <Loader2 className="h-3.5 w-3.5 animate-spin" />
                                            )}
                                            <span>
                                                {testingConnection
                                                    ? 'Testing…'
                                                    : 'Test connection'}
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
